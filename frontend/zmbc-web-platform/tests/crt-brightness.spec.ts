/**
 * CRT preset brightness regression — browser e2e.
 *
 * The CRT fragment shaders run on the GPU, so the pixel-level assertions
 * here compile each preset against a real WebGL2 context in Chromium and
 * render a full-white 1×1 texture onto a fullscreen quad. Three invariants
 * guard the defects found in review:
 *
 *   1. **No brightness crush** — every preset must keep the frame's average
 *      brightness high on a white input. The old shadow-mask/aperture/
 *      phosphor channel multipliers averaged 0.55–0.75× (frames read as
 *      36–54 % white), and the scanline `-= sin(...)` clipped on white.
 *   2. **Vignette darkens corners, not the centre** — the old
 *      `smoothstep(0.6, 0.3, d)` had reversed edges, so the vignette
 *      darkened the middle of the screen to 0.55–0.7× across almost the
 *      whole frame. With ascending edges (0.3 → 0.6) the centre must stay
 *      near-full while the corners dim.
 *   3. **The phosphor triads still tint** — the presets must not have been
 *      reduced to plain passthrough; the RGB channel pattern must differ
 *      per pixel.
 *
 * Run with:
 *   npx playwright test tests/crt-brightness.spec.ts
 */

import { test, expect } from "@playwright/test";
import {
  CRT_APERTURE_GRILLE,
  CRT_PHOSPHOR_RGB,
  CRT_SCANLINE,
  CRT_SHADOW_MASK,
  CRT_VERTEX,
} from "../../zmbc-web-player-shared/src/shaders";

const PRESETS: [string, string][] = [
  ["scanline", CRT_SCANLINE],
  ["shadow-mask", CRT_SHADOW_MASK],
  ["aperture-grille", CRT_APERTURE_GRILLE],
  ["phosphor-rgb", CRT_PHOSPHOR_RGB],
];

/** Render `fs` on a white texture in a real WebGL2 context and read back
 *  the centre, corner, and whole-frame average brightness, plus the RGB
 *  spread at several centre-region pixels (proves the preset tints). */
async function measure(
  page: import("@playwright/test").Page,
  fs: string,
): Promise<{ center: number; corner: number; avg: number; maxSpread: number }> {
  return page.evaluate(
    async ({ vs, fs }) => {
      const canvas = document.createElement("canvas");
      canvas.width = 480;
      canvas.height = 270;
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
      gl.linkProgram(prog);
      if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
        throw new Error(gl.getProgramInfoLog(prog) ?? "link failed");
      }
      gl.useProgram(prog);

      const buf = gl.createBuffer()!;
      gl.bindBuffer(gl.ARRAY_BUFFER, buf);
      gl.bufferData(
        gl.ARRAY_BUFFER,
        new Float32Array([-1, -1, 1, -1, 1, 1, -1, -1, 1, 1, -1, 1]),
        gl.STATIC_DRAW,
      );
      const loc = gl.getAttribLocation(prog, "a_pos");
      gl.enableVertexAttribArray(loc);
      gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);

      const tex = gl.createTexture()!;
      gl.bindTexture(gl.TEXTURE_2D, tex);
      gl.texImage2D(
        gl.TEXTURE_2D, 0, gl.RGBA, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE,
        new Uint8Array([255, 255, 255, 255]),
      );
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
      gl.uniform1i(gl.getUniformLocation(prog, "u_texture"), 0);

      gl.clearColor(0, 0, 0, 1);
      gl.clear(gl.COLOR_BUFFER_BIT);
      gl.viewport(0, 0, 480, 270);
      gl.drawArrays(gl.TRIANGLES, 0, 6);

      const px = new Uint8Array(480 * 270 * 4);
      gl.readPixels(0, 0, 480, 270, gl.RGBA, gl.UNSIGNED_BYTE, px);
      const at = (x: number, y: number) => {
        const i = (y * 480 + x) * 4;
        return [px[i], px[i + 1], px[i + 2]];
      };
      const centerRGB = at(240, 135);
      const center = Math.round((centerRGB[0] + centerRGB[1] + centerRGB[2]) / 3);
      const cornerRGB = at(8, 8);
      const corner = Math.round((cornerRGB[0] + cornerRGB[1] + cornerRGB[2]) / 3);
      // Max RGB spread over a 5×5 patch around the centre: a tinting
      // preset (mask/stripe/dot) must show channel variation somewhere in
      // the patch (a single centre pixel can land on a flat surround).
      let maxSpread = 0;
      for (let y = 130; y <= 140; y++) {
        for (let x = 235; x <= 245; x++) {
          const c = at(x, y);
          const spread = Math.max(c[0], c[1], c[2]) - Math.min(c[0], c[1], c[2]);
          if (spread > maxSpread) maxSpread = spread;
        }
      }
      let sum = 0;
      for (let i = 0; i < px.length; i += 4) {
        sum += (px[i] + px[i + 1] + px[i + 2]) / 3;
      }
      return {
        center,
        corner,
        avg: Math.round(sum / (480 * 270)),
        maxSpread: Math.round(maxSpread),
      };
    },
    { vs: CRT_VERTEX, fs },
  );
}

test.describe("CRT presets preserve brightness", () => {
  for (const [name, fs] of PRESETS) {
    test(`${name}: keeps the frame bright, vignette darkens corners not centre`, async ({
      page,
    }) => {
      const r = await measure(page, fs);

      // Whole-frame average must stay ≥ 70 % of white (the old presets
      // read 36–54 %; scanline's centre was 67 %). The phosphor triads
      // deliberately tint per-pixel channels, so 100 % is not expected.
      expect(r.avg).toBeGreaterThanOrEqual(180);

      // Vignette: corners must be visibly dimmer than the centre (ascending
      // smoothstep darkens the frame edge, never the middle).
      expect(r.center).toBeGreaterThan(r.corner + 10);

      // The mask/stripe/dot presets must still tint the picture — a plain
      // passthrough would have zero channel spread everywhere. (Scanline is
      // a brightness-only effect by design, so its spread may be 0.)
      if (name !== "scanline") {
        expect(r.maxSpread).toBeGreaterThan(5);
      }
    });
  }
});
