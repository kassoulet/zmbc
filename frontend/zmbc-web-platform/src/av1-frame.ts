/**
 * Frame conversion shared by the AV1 encoder and its per-GOP encode workers.
 *
 * Kept out of `av1-encode.ts` so a worker can use it without importing the
 * module that spawns the workers.
 */

/** Pixel format the chosen AV1 profile feeds to WebCodecs. */
export type Av1PixelFormat = "I444" | "I420";

/**
 * Colour description the encoder is told about. Pixels are converted with
 * BT.709 full-range coefficients below, so frames must carry exactly this tag
 * or players would guess a different matrix/range and shift colours. Full
 * range keeps all 256 levels per channel (limited range squeezes them into 220).
 */
export const AV1_COLOR_SPACE = {
  primaries: "bt709",
  transfer: "iec61966-2-1",
  matrix: "bt709",
  fullRange: true,
} as const;

const yOf = (r: number, g: number, b: number) => (54 * r + 183 * g + 19 * b + 128) >> 8;
// Capped at 255: pure blue (U) / pure red (V) reach 256, which a Uint8Array
// would wrap to 0 and turn saturated colours into their opposites.
const uOf = (r: number, g: number, b: number) => Math.min(255, ((-29 * r - 99 * g + 128 * b + 128) >> 8) + 128);
const vOf = (r: number, g: number, b: number) => Math.min(255, ((128 * r - 116 * g - 12 * b + 128) >> 8) + 128);

/**
 * RGBA → planar I444 (BT.709 full range, 4:4:4), the preferred format.
 *
 * WebCodecs can take an RGBA `VideoFrame`, but what the encoder does with it
 * is implementation-defined; feeding I444 keeps the muxed `av1C`'s chroma
 * flags (4:4:4, 8-bit) true by construction.
 */
export function rgbaToI444(rgba: Uint8Array, width: number, height: number): Uint8Array {
  const planeSize = width * height;
  const out = new Uint8Array(planeSize * 3);
  for (let i = 0; i < planeSize; i++) {
    const at = i * 4;
    const r = rgba[at];
    const g = rgba[at + 1];
    const b = rgba[at + 2];
    out[i] = yOf(r, g, b);
    out[planeSize + i] = uOf(r, g, b);
    out[planeSize * 2 + i] = vOf(r, g, b);
  }
  return out;
}

/**
 * RGBA → planar 10-bit I444 (BT.709 full range, 4:4:4), for the wasm encoder.
 *
 * The source is 8-bit, so each 8-bit code is lifted by two bits (×4): that is
 * exactly reversible, keeps achromatic chroma at 512, and gives rav1e ten bits
 * of headroom for the transform/quantiser. Samples are 0–1023.
 */
export function rgbaToI44410(rgba: Uint8Array, width: number, height: number): Uint16Array {
  const planeSize = width * height;
  const out = new Uint16Array(planeSize * 3);
  for (let i = 0; i < planeSize; i++) {
    const at = i * 4;
    const r = rgba[at];
    const g = rgba[at + 1];
    const b = rgba[at + 2];
    out[i] = yOf(r, g, b) << 2;
    out[planeSize + i] = uOf(r, g, b) << 2;
    out[planeSize * 2 + i] = vOf(r, g, b) << 2;
  }
  return out;
}

/**
 * RGBA → planar I420 (BT.709 full range, 4:2:0), the fallback for browsers
 * whose AV1 encoder has no 4:4:4 support. Dimensions must be even;
 * `padRgba` grows odd captures first.
 */
export function rgbaToI420(rgba: Uint8Array, width: number, height: number): Uint8Array {
  const ySize = width * height;
  const chromaWidth = (width + 1) >> 1;
  const chromaHeight = (height + 1) >> 1;
  const out = new Uint8Array(ySize + 2 * chromaWidth * chromaHeight);
  const uPlane = ySize;
  const vPlane = ySize + chromaWidth * chromaHeight;

  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const at = (y * width + x) * 4;
      const r = rgba[at];
      const g = rgba[at + 1];
      const b = rgba[at + 2];
      out[y * width + x] = yOf(r, g, b);
    }
  }
  for (let cy = 0; cy < chromaHeight; cy++) {
    for (let cx = 0; cx < chromaWidth; cx++) {
      let r = 0;
      let g = 0;
      let b = 0;
      let n = 0;
      for (let dy = 0; dy < 2; dy++) {
        const sy = cy * 2 + dy;
        if (sy >= height) continue;
        for (let dx = 0; dx < 2; dx++) {
          const sx = cx * 2 + dx;
          if (sx >= width) continue;
          const at = (sy * width + sx) * 4;
          r += rgba[at];
          g += rgba[at + 1];
          b += rgba[at + 2];
          n++;
        }
      }
      r = Math.round(r / n);
      g = Math.round(g / n);
      b = Math.round(b / n);
      const index = cy * chromaWidth + cx;
      out[uPlane + index] = uOf(r, g, b);
      out[vPlane + index] = vOf(r, g, b);
    }
  }
  return out;
}

/** Grow `rgba` from `w×h` to `toW×toH`, replicating the last row/column. */
export function padRgba(
  rgba: Uint8Array,
  width: number,
  height: number,
  toWidth: number,
  toHeight: number,
): Uint8Array {
  const out = new Uint8Array(toWidth * toHeight * 4);
  for (let y = 0; y < toHeight; y++) {
    const sy = Math.min(y, height - 1);
    for (let x = 0; x < toWidth; x++) {
      const sx = Math.min(x, width - 1);
      const from = (sy * width + sx) * 4;
      const to = (y * toWidth + x) * 4;
      out[to] = rgba[from];
      out[to + 1] = rgba[from + 1];
      out[to + 2] = rgba[from + 2];
      out[to + 3] = rgba[from + 3];
    }
  }
  return out;
}
