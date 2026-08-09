/**
 * @vitest-environment node
 *
 * Unit tests for the TS bilinear resampler (`./resample`) — the browser
 * mirror of `zmbc-core/src/resample.rs`. The same properties the
 * Rust tests pin (solid colours byte-exact, identity, zero-guards, no
 * aliasing on 2px stripes, smooth hard boundaries) must hold here so
 * in-browser grids pixel-match the server-generated AVIF grids.
 */
import { describe, expect, it } from "vitest";
import { resampleBilinear } from "./resample";

function solid(width: number, height: number, c: [number, number, number, number]): Uint8ClampedArray {
  const buf = new Uint8ClampedArray(width * height * 4);
  for (let i = 0; i < width * height; i++) buf.set(c, i * 4);
  return buf;
}

describe("resampleBilinear", () => {
  it("preserves a solid colour byte-exact down and up", () => {
    const c: [number, number, number, number] = [10, 20, 30, 255];
    const src = solid(640, 480, c);

    const small = resampleBilinear(src, 640, 480, 160, 120);
    expect(small.length).toBe(160 * 120 * 4);
    for (let i = 0; i < small.length; i += 4) {
      expect([small[i], small[i + 1], small[i + 2], small[i + 3]]).toEqual(c);
    }

    const one = new Uint8ClampedArray([10, 20, 30, 255]);
    const big = resampleBilinear(one, 1, 1, 160, 120);
    expect(big.length).toBe(160 * 120 * 4);
    for (let i = 0; i < big.length; i += 4) {
      expect([big[i], big[i + 1], big[i + 2], big[i + 3]]).toEqual(c);
    }
  });

  it("identity returns a copy", () => {
    const src = solid(8, 8, [7, 8, 9, 255]);
    const out = resampleBilinear(src, 8, 8, 8, 8);
    expect(out).toEqual(src);
    expect(out).not.toBe(src);
  });

  it("zero guards return empty", () => {
    const buf = solid(8, 8, [0, 0, 0, 255]);
    expect(resampleBilinear(buf, 8, 8, 0, 4).length).toBe(0);
    expect(resampleBilinear(buf, 8, 8, 4, 0).length).toBe(0);
    expect(resampleBilinear(new Uint8ClampedArray(0), 0, 0, 4, 4).length).toBe(0);
  });

  it("averages 2px stripes to the linear-light mid-point (no dropped rows)", () => {
    // 640×480, rows alternate 2px black / 2px white → 4:1 downscale.
    const w = 640;
    const h = 480;
    const src = new Uint8ClampedArray(w * h * 4);
    for (let y = 0; y < h; y++) {
      const c = y % 4 < 2 ? 0 : 255;
      for (let x = 0; x < w; x++) src.set([c, c, c, 255], (y * w + x) * 4);
    }

    const out = resampleBilinear(src, w, h, 160, 120);
    expect(out.length).toBe(160 * 120 * 4);

    let sum = 0;
    let min = 255;
    let max = 0;
    for (let i = 0; i < out.length; i += 4) {
      const v = out[i];
      sum += v;
      min = Math.min(min, v);
      max = Math.max(max, v);
    }
    const mean = sum / (160 * 120);
    // Every row holds the 50% duty-cycle *linear-light* average (~188;
    // gamma-space blending would give ~128), none of the all-black /
    // all-white "dropped row" artefacts NN produces.
    expect(min).toBeGreaterThan(175);
    expect(max).toBeLessThan(200);
    expect(Math.abs(mean - 188)).toBeLessThan(8);
  });

  it("keeps a hard red/blue boundary at its mapped position", () => {
    // 320×200: top half red, bottom half blue → 160×120 (stretch).
    const w = 320;
    const h = 200;
    const src = new Uint8ClampedArray(w * h * 4);
    for (let y = 0; y < h; y++) {
      const c = y < 100 ? [255, 0, 0, 255] : [0, 0, 255, 255];
      for (let x = 0; x < w; x++) src.set(c, (y * w + x) * 4);
    }

    const out = resampleBilinear(src, w, h, 160, 120);
    expect(out.length).toBe(160 * 120 * 4);

    const px = (x: number, y: number) => out.slice((y * 160 + x) * 4, (y * 160 + x) * 4 + 3);
    const red = (p: Uint8ClampedArray) => p[0] > 200 && p[2] < 100;
    const blue = (p: Uint8ClampedArray) => p[2] > 200 && p[0] < 100;

    // Far from the boundary: pure halves (also proves no letterbox bars).
    expect(red(px(80, 0))).toBe(true);
    expect(blue(px(80, 119))).toBe(true);
    // The stretch mapping: the red/blue boundary lands at row ≈60
    // (src_y ≈ (y+0.5)·200/120 − 0.5 → 100 at y ≈ 59.8), same as NN.
    const firstBlue = (() => {
      for (let y = 0; y < 120; y++) if (blue(px(80, y))) return y;
      throw new Error("bottom half must be blue");
    })();
    expect(firstBlue).toBeGreaterThanOrEqual(56);
    expect(firstBlue).toBeLessThanOrEqual(63);
  });

  it("preserves alpha", () => {
    const src = solid(320, 240, [0, 0, 0, 255]);
    const out = resampleBilinear(src, 320, 240, 160, 120);
    for (let i = 3; i < out.length; i += 4) expect(out[i]).toBe(255);
  });
});
