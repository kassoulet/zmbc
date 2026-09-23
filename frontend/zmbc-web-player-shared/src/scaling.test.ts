import { describe, it, expect } from "vitest";
import {
  grayRow,
  imageFrom,
  integerScale,
  scalingSamplePixel,
  type Rgba,
} from "./scaling";

/** Canvas height that keeps the source aspect.
 *
 *  `Renderer.resize()` applies ONE uniform scale to both axes, so the
 *  backing store always keeps the source aspect. Tests must do the same:
 *  the prescale is per axis, `floor(canvas / source)`, so the height must
 *  track the source aspect for a 1-row source to exercise the integer-block
 *  path vertically as well. */
const fitHeight = (canvasW: number, src: { width: number; height: number }) =>
  (canvasW * src.height) / src.width;

/** Render one row as full RGBA. */
function renderRowRgba(values: readonly number[], canvasW: number): Rgba[] {
  const src = grayRow(values);
  const canvasH = fitHeight(canvasW, src);
  return Array.from({ length: canvasW }, (_, x) =>
    scalingSamplePixel(src, x, 0, canvasW, canvasH),
  );
}

/** Render one row of output luma (green channel) for a 1-row source. */
function renderRow(values: readonly number[], canvasW: number): number[] {
  return renderRowRgba(values, canvasW).map((px) => px[1]);
}

/** A hard black→white step at texel `at` in a `w`-wide row. */
const step = (w: number, at: number): number[] =>
  Array.from({ length: w }, (_, i) => (i < at ? 0 : 1));

describe("integerScale", () => {
  it("floors to whole source pixels — the 'sharp' in sharp bilinear", () => {
    // 320×240 into 1440×1080 is a 4.5× fit; the prescale takes 4 and leaves
    // the 0.5 remainder to the bilinear pass.
    expect(integerScale(320, 240, 1440, 1080)).toEqual([4, 4]);
    expect(integerScale(320, 240, 1280, 960)).toEqual([4, 4]);
  });

  it("never drops below 1, even when the canvas is smaller than the source", () => {
    // Guards against a zero/negative scale making `intermediate` collapse.
    expect(integerScale(640, 480, 320, 240)).toEqual([1, 1]);
    expect(integerScale(640, 480, 0, 0)).toEqual([1, 1]);
  });

  it("is per axis — a 4:3 pixel aspect prescales rows further than columns", () => {
    // 320×200 shown at 4:3 in 1440×1080: 4.5× across, 5.4× down.
    expect(integerScale(320, 200, 1440, 1080)).toEqual([4, 5]);
    expect(integerScale(320, 240, 3200, 480)).toEqual([10, 2]);
  });
});

describe("pixel aspect (per-axis prescale)", () => {
  it("an exact 5×/6× canvas reproduces nearest neighbour on both axes", () => {
    // 320×200 at PAR 4:3, integer 5×: 1600×1200 — every block 5 wide, 6 tall.
    const w = 4, h = 3;
    const texels: Rgba[] = Array.from({ length: w * h }, (_, i) => [i / 12, i / 12, i / 12, 1]);
    const src = imageFrom(w, h, texels);
    for (let y = 0; y < h * 6; y++) {
      for (let x = 0; x < w * 5; x++) {
        const px = scalingSamplePixel(src, x, y, w * 5, h * 6);
        const want = texels[Math.floor(y / 6) * w + Math.floor(x / 5)];
        expect(px[1]).toBeCloseTo(want[1], 10);
      }
    }
  });
});

describe("smooth (plain bilinear)", () => {
  it("ramps inside a source pixel where sharp bilinear stays flat", () => {
    const src = grayRow([0, 1]);
    const smooth = Array.from({ length: 8 }, (_, x) => scalingSamplePixel(src, x, 0, 8, 4, false)[1]);
    const sharp = Array.from({ length: 8 }, (_, x) => scalingSamplePixel(src, x, 0, 8, 4, true)[1]);
    // Bilinear: strictly increasing across the middle of the image.
    expect(smooth[2]).toBeGreaterThan(smooth[1]);
    expect(smooth[3]).toBeGreaterThan(smooth[2]);
    // Sharp: flat blocks (exact 4× → nearest).
    expect(sharp.slice(0, 4)).toEqual([0, 0, 0, 0]);
    expect(sharp.slice(4)).toEqual([1, 1, 1, 1]);
  });
});

describe("sharp bilinear (two-pass)", () => {
  it("keeps integer blocks flat — no gradient inside a source pixel", () => {
    // A per-texel ramp at exactly 4×: within each block of 4 output pixels
    // the value must not move. Plain bilinear would ramp continuously.
    const src = [0, 0.25, 0.5, 0.75, 1];
    const row = renderRow(src, src.length * 4);
    for (let block = 0; block < src.length; block++) {
      const inside = row.slice(block * 4, block * 4 + 4);
      for (const v of inside) {
        expect(v).toBeCloseTo(inside[0], 10);
      }
    }
  });

  it("confines the seam blend to about one output pixel", () => {
    // The whole point of the mode: a hard edge stays hard, with only a
    // hairline of blend where two blocks meet.
    const row = renderRow(step(320, 160), 1440);
    const blended = row.filter((v) => v > 0.001 && v < 0.999);
    expect(blended.length).toBeLessThanOrEqual(2);
    // …and it lands at the edge, not somewhere else.
    const first = row.findIndex((v) => v > 0.001);
    expect(first).toBeGreaterThanOrEqual(718);
    expect(first).toBeLessThanOrEqual(721);
  });

  it("reproduces the source exactly at 1:1", () => {
    const src = [0, 1, 0.5, 0.25];
    expect(renderRow(src, src.length)).toEqual(src);
  });

  it("introduces no colour shift", () => {
    for (const px of renderRowRgba(step(320, 160), 1440)) {
      expect(px[0]).toBeCloseTo(px[2], 10);
      expect(px[0]).toBeCloseTo(px[1], 10);
    }
  });
});

describe("edge handling", () => {
  // Regression: `ipos` is negative at the first output pixel whenever the
  // canvas exceeds the intermediate image. Clamping `base` while taking the
  // fraction from the UNCLAMPED position left the wrapped fraction in play,
  // so the leftmost column rendered ~0.9 instead of texel 0's 0.0.
  const firstTexelIsBlack = [0, 1, ...Array(318).fill(0)];

  it("renders the leftmost column as source texel 0 across fill scales in [1,2)", () => {
    // This is the band where the bug was visible: s === 1, canvas > source.
    for (const canvasW of [340, 400, 440, 480, 560, 600, 639]) {
      const row = renderRow(firstTexelIsBlack, canvasW);
      expect(row[0], `canvasW=${canvasW}`).toBeCloseTo(0, 10);
    }
  });

  it("renders the leftmost column as source texel 0 at higher scales too", () => {
    for (const canvasW of [640, 960, 1440, 1920, 3200]) {
      const row = renderRow(firstTexelIsBlack, canvasW);
      expect(row[0], `canvasW=${canvasW}`).toBeCloseTo(0, 10);
    }
  });

  it("renders the topmost row as source texel 0 (the vertical mirror)", () => {
    // Same defect on Y — the shared helper fixes both axes at once.
    const src = imageFrom(1, 320, [
      [0, 0, 0, 1],
      [1, 1, 1, 1],
      ...Array(318).fill([0, 0, 0, 1] as Rgba),
    ]);
    for (const canvasH of [400, 480, 600]) {
      const canvasW = canvasH / src.height; // keep the source aspect
      const top = scalingSamplePixel(src, 0, 0, canvasW, canvasH);
      expect(top[1], `canvasH=${canvasH}`).toBeCloseTo(0, 10);
    }
  });

  it("renders the rightmost column as the last source texel", () => {
    const lastWhite = [...Array(319).fill(0), 1];
    for (const canvasW of [400, 1440, 3200]) {
      const row = renderRow(lastWhite, canvasW);
      expect(row[canvasW - 1], `canvasW=${canvasW}`).toBeCloseTo(1, 10);
    }
  });
});
