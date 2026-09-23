/**
 * CRT shaders — browser e2e against a real WebGL2 context.
 *
 * The CRT tier is one source-space shader (`CRT_LITE_FRAGMENT`) driven by
 * per-preset uniforms, so these tests compile it in Chromium and render
 * flat source textures through every preset:
 *
 *   1. **No brightness crush** — on a white source the frame must stay
 *      bright: the beam gaps and the mask remove light, the boost must put
 *      it back (the pre-rewrite presets read 36–54 % white at one point).
 *   2. **Scanlines follow SOURCE rows** — on a flat grey source a column
 *      shows exactly one dark gap per source row. The old presets drew a
 *      fixed ~4 px sine in output space, unrelated to the picture.
 *   3. **Small scales stay clean** — at < 1.5 output px per source row the
 *      scanlines fade out entirely instead of aliasing into moiré.
 *   4. **Vignette darkens corners, not the centre.**
 *   5. **Masks still tint** — the mask presets must show per-pixel RGB
 *      variation, the scanline-only preset must not.
 *
 * Plus: the scaling shader and both CRT Deluxe programs compile and link
 * (the unit suite mocks WebGL and cannot catch a GLSL error).
 *
 * Run with:
 *   npx playwright test tests/crt-brightness.spec.ts
 */

import { test, expect, type Page } from "@playwright/test";
import {
  CRT_LITE_FRAGMENT,
  CRT_PRESETS,
  CRT_VERTEX,
  NEAREST_VERTEX,
  NOFLIP_VERTEX,
  SCALING_TWOPASS_FRAGMENT,
  crtParams,
  type CrtLiteParams,
} from "../../zmbc-web-player-shared/src/shaders";
import {
  CRT_DELUXE_BLEND_FRAGMENT,
  CRT_DELUXE_POST_FRAGMENT,
} from "../../zmbc-web-player-shared/src/crt-deluxe";

const OUT_W = 480;
const OUT_H = 270;

interface Frame {
  /** RGB bytes, row 0 = bottom (GL readPixels order). */
  px: number[];
  w: number;
  h: number;
}

/** Render `fs` over a flat `texW`×`texH` source of grey `value` (0‥255)
 *  into an OUT_W×OUT_H canvas and read the pixels back. `uniforms` maps
 *  names to 1–4 floats. */
async function render(
  page: Page,
  vs: string,
  fs: string,
  texW: number,
  texH: number,
  value: number,
  uniforms: Record<string, number[]>,
): Promise<Frame> {
  return page.evaluate(
    ({ vs, fs, texW, texH, value, uniforms, W, H }) => {
      const canvas = document.createElement("canvas");
      canvas.width = W;
      canvas.height = H;
      document.body.appendChild(canvas);
      const gl = canvas.getContext("webgl2")!;
      const compile = (type: number, src: string) => {
        const s = gl.createShader(type)!;
        gl.shaderSource(s, src);
        gl.compileShader(s);
        if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) {
          throw new Error(gl.getShaderInfoLog(s) ?? "compile failed");
        }
        return s;
      };
      const prog = gl.createProgram()!;
      gl.attachShader(prog, compile(gl.VERTEX_SHADER, vs));
      gl.attachShader(prog, compile(gl.FRAGMENT_SHADER, fs));
      gl.bindAttribLocation(prog, 0, "a_pos");
      gl.bindAttribLocation(prog, 1, "a_tex");
      gl.linkProgram(prog);
      if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
        throw new Error(gl.getProgramInfoLog(prog) ?? "link failed");
      }
      gl.useProgram(prog);

      const quad = (loc: number, data: number[]) => {
        const buf = gl.createBuffer()!;
        gl.bindBuffer(gl.ARRAY_BUFFER, buf);
        gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(data), gl.STATIC_DRAW);
        gl.enableVertexAttribArray(loc);
        gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
      };
      quad(0, [-1, -1, 1, -1, 1, 1, -1, -1, 1, 1, -1, 1]);
      quad(1, [0, 1, 1, 1, 1, 0, 0, 1, 1, 0, 0, 0]);

      const tex = gl.createTexture()!;
      gl.bindTexture(gl.TEXTURE_2D, tex);
      const data = new Uint8Array(texW * texH * 4).fill(value);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, texW, texH, 0, gl.RGBA, gl.UNSIGNED_BYTE, data);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
      for (const name of ["u_texture", "u_accum", "u_current"]) {
        const l = gl.getUniformLocation(prog, name);
        if (l) gl.uniform1i(l, 0);
      }
      for (const [name, v] of Object.entries(uniforms)) {
        const l = gl.getUniformLocation(prog, name);
        if (!l) continue;
        if (v.length === 1) gl.uniform1f(l, v[0]);
        else if (v.length === 2) gl.uniform2f(l, v[0], v[1]);
        else if (v.length === 3) gl.uniform3f(l, v[0], v[1], v[2]);
        else gl.uniform4f(l, v[0], v[1], v[2], v[3]);
      }

      gl.viewport(0, 0, W, H);
      gl.drawArrays(gl.TRIANGLES, 0, 6);
      const raw = new Uint8Array(W * H * 4);
      gl.readPixels(0, 0, W, H, gl.RGBA, gl.UNSIGNED_BYTE, raw);
      const px: number[] = [];
      for (let i = 0; i < raw.length; i += 4) px.push(raw[i], raw[i + 1], raw[i + 2]);
      canvas.remove();
      return { px, w: W, h: H };
    },
    { vs, fs, texW, texH, value, uniforms, W: OUT_W, H: OUT_H },
  );
}

const rgb = (f: Frame, x: number, y: number) => {
  const i = (y * f.w + x) * 3;
  return [f.px[i], f.px[i + 1], f.px[i + 2]];
};
const luma = (c: number[]) => (c[0] + c[1] + c[2]) / 3;
const average = (f: Frame) => {
  let s = 0;
  for (let i = 0; i < f.px.length; i++) s += f.px[i];
  return s / f.px.length;
};

function crtUniforms(p: CrtLiteParams, texW: number, texH: number): Record<string, number[]> {
  return {
    u_videoSize: [texW, texH],
    u_canvasSize: [OUT_W, OUT_H],
    u_scan: [p.scanline, p.beamDark, p.beamBright],
    u_mask: [p.maskType, p.maskStrength],
    u_geom: [p.curvature, p.vignette, p.boost],
  };
}

/** Count the dark gaps (local luma minima well below the local maximum)
 *  down column `x`, ignoring the outermost rows. */
function countGaps(f: Frame, x: number): number {
  const col = Array.from({ length: f.h }, (_, y) => luma(rgb(f, x, y)));
  const peak = Math.max(...col);
  const floor = Math.min(...col);
  if (peak - floor < 8) return 0; // flat column: no scanlines at all
  const threshold = floor + (peak - floor) * 0.5;
  let gaps = 0;
  let inGap = false;
  for (let y = 0; y < f.h; y++) {
    const dark = col[y] < threshold;
    if (dark && !inGap) gaps++;
    inGap = dark;
  }
  return gaps;
}

const TIER = CRT_PRESETS.filter((p) => p !== "off");

test.describe("CRT tier presets", () => {
  for (const name of TIER) {
    const p = crtParams(name)!;

    test(`${name}: white stays bright, the vignette only darkens corners`, async ({ page }) => {
      // 64×36 → 480×270 is 7.5 output px per source px: full effect strength.
      const f = await render(page, CRT_VERTEX, CRT_LITE_FRAGMENT, 64, 36, 255, crtUniforms(p, 64, 36));
      expect(average(f)).toBeGreaterThanOrEqual(150);
      // Centre band (averaged over a source row so a scanline gap cannot
      // decide it) vs the corner region.
      let centre = 0;
      let corner = 0;
      for (let y = 0; y < 8; y++) {
        for (let x = 0; x < 8; x++) {
          centre += luma(rgb(f, 236 + x, 131 + y));
          corner += luma(rgb(f, 12 + x, 12 + y));
        }
      }
      if (p.vignette > 0 || p.curvature > 0) expect(centre).toBeGreaterThan(corner);
      else expect(centre).toBeGreaterThanOrEqual(corner - 64);
    });

    test(`${name}: one scanline per SOURCE row, at any scale`, async ({ page }) => {
      // Mask off: the slot mask's own horizontal bars would read as gaps.
      const beamOnly = { ...p, maskType: 0 as const, maskStrength: 0 };
      for (const rows of [36, 45]) {
        const f = await render(page, CRT_VERTEX, CRT_LITE_FRAGMENT, 64, rows, 160, crtUniforms(beamOnly, 64, rows));
        const gaps = countGaps(f, 241);
        // Edge rows may or may not show a partial gap.
        expect(gaps).toBeGreaterThanOrEqual(rows - 2);
        expect(gaps).toBeLessThanOrEqual(rows + 1);
      }
    });

    test(`${name}: below 1.5 px per row the scanlines fade out (no moiré)`, async ({ page }) => {
      // 400×240 source into 480×270: 1.125 px per row. Geometry off: the
      // vignette / curved edge would darken the column ends.
      const flat = { ...p, vignette: 0, curvature: 0 };
      const f = await render(page, CRT_VERTEX, CRT_LITE_FRAGMENT, 400, 240, 160, crtUniforms(flat, 400, 240));
      expect(countGaps(f, 241)).toBe(0);
    });

    test(`${name}: the mask tints only when the preset has one`, async ({ page }) => {
      const f = await render(page, CRT_VERTEX, CRT_LITE_FRAGMENT, 64, 36, 160, crtUniforms(p, 64, 36));
      let maxSpread = 0;
      for (let y = 130; y <= 140; y++) {
        for (let x = 235; x <= 245; x++) {
          const c = rgb(f, x, y);
          maxSpread = Math.max(maxSpread, Math.max(...c) - Math.min(...c));
        }
      }
      if (p.maskType === 0) expect(maxSpread).toBeLessThanOrEqual(2);
      else expect(maxSpread).toBeGreaterThan(5);
    });
  }
});

// @matrix: the GLSL must compile on every engine's shader translator, not
// just ANGLE/Chromium — so this group also runs on Firefox (and WebKit).
test.describe("every program compiles and links in real WebGL2 @matrix", () => {
  test("CRT tier: every preset renders a bright white frame", async ({ page }) => {
    for (const name of TIER) {
      const f = await render(page, CRT_VERTEX, CRT_LITE_FRAGMENT, 64, 36, 255, crtUniforms(crtParams(name)!, 64, 36));
      expect(average(f)).toBeGreaterThanOrEqual(150);
    }
  });

  test("scaling shader: sharp and smooth both pass a flat source through", async ({ page }) => {
    for (const sharp of [1, 0]) {
      const f = await render(page, NEAREST_VERTEX, SCALING_TWOPASS_FRAGMENT, 64, 36, 200, {
        u_videoSize: [64, 36],
        u_canvasSize: [OUT_W, OUT_H],
        u_sharp: [sharp],
      });
      expect(Math.round(average(f))).toBe(200);
    }
  });

  test("CRT Deluxe post: a clean preset keeps a flat image close to its input", async ({ page }) => {
    const f = await render(page, NOFLIP_VERTEX, CRT_DELUXE_POST_FRAGMENT, OUT_W, OUT_H, 160, {
      u_resolution: [OUT_W, OUT_H],
      u_time: [0],
      u_details: [1],
      u_destruction: [0.2],
      u_fx0: [0.5, 0, 0.1, 0.2],
      u_fx1: [0.3, 0, 0, 0],
      u_blur_px: [3],
      u_flicker_hz: [60],
    });
    const centre = luma(rgb(f, 240, 135));
    expect(centre).toBeGreaterThanOrEqual(150);
    expect(centre).toBeLessThanOrEqual(215);
  });

  test("CRT Deluxe post: warp bends the frame edge to black", async ({ page }) => {
    const f = await render(page, NOFLIP_VERTEX, CRT_DELUXE_POST_FRAGMENT, OUT_W, OUT_H, 160, {
      u_resolution: [OUT_W, OUT_H],
      u_time: [0],
      u_details: [1],
      u_destruction: [1],
      u_fx0: [0, 0, 0, 0],
      u_fx1: [0, 1, 0, 0],
      u_blur_px: [1],
      u_flicker_hz: [60],
    });
    expect(luma(rgb(f, 0, 0))).toBe(0);
    expect(luma(rgb(f, 240, 135))).toBeGreaterThan(100);
  });

  test("CRT Deluxe ghost blend links", async ({ page }) => {
    const f = await render(page, NOFLIP_VERTEX, CRT_DELUXE_BLEND_FRAGMENT, 8, 8, 100, {
      u_ghost_factor: [0.7],
    });
    expect(Math.round(average(f))).toBe(100);
  });
});
