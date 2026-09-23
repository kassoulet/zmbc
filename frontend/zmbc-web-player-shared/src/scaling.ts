/**
 * Viewport scaling math — CPU mirror of `SCALING_TWOPASS_FRAGMENT` in
 * `shaders.ts`.
 *
 * The shipped scaler is the fragment shader; this is the executable
 * reference for it. The renderer's own tests run against a mock WebGL
 * context, which can assert program counts and canvas sizing but cannot
 * evaluate GLSL — so before this module the pixel math had no coverage at
 * all, and two defects (a zoom-dependent subpixel fringe and a wrong
 * leftmost column) shipped unnoticed. Same mirroring pattern as
 * `resample.ts` ↔ `zmbc-core/src/resample.rs`.
 *
 * **Keep in step with the GLSL.** Every function here is a line-for-line
 * port: same `s` derivation, same clamp-then-split order, same tap
 * positions. A change to one without the other silently invalidates the
 * tests that guard the shader.
 *
 * ## Sharp bilinear
 *
 * The prescale is per axis (`sx`, `sy`): a 4:3 pixel aspect stretches rows
 * but not columns, so the two axes land on different whole multiples. The
 * `smooth` mode forces `sx = sy = 1`, which is plain bilinear.
 *
 * The source is integer-scaled with nearest-neighbour sampling into an
 * `intermediate` image (crisp pixel blocks), which is then bilinear-scaled
 * to fill the viewport. Inside an integer block all four taps land on the
 * same source texel, so the block stays flat; only across a block seam does
 * the fraction blend, over a zone ~1 output pixel wide. Both steps collapse
 * into one pass by mapping each output pixel into the intermediate grid.
 */

/** A sampled RGBA value, components in 0..1 (GLSL `vec4`). */
export type Rgba = readonly [number, number, number, number];

/** Source image addressed in texels; `at` replicates edge pixels. */
export interface SourceImage {
  width: number;
  height: number;
  /** Texel fetch. Callers clamp; this mirrors a NEAREST-filtered sampler. */
  at(x: number, y: number): Rgba;
}

const clamp = (v: number, lo: number, hi: number): number =>
  Math.max(lo, Math.min(hi, v));

const mix = (a: Rgba, b: Rgba, t: number): Rgba => [
  a[0] + (b[0] - a[0]) * t,
  a[1] + (b[1] - a[1]) * t,
  a[2] + (b[2] - a[2]) * t,
  a[3] + (b[3] - a[3]) * t,
];

/**
 * Integer prescale factors: how many whole source texels fit on each axis,
 * at least 1. Mirrors `vec2 s = max(floor(u_canvasSize / u_videoSize), 1.0)`.
 *
 * The floor is what makes the mode *sharp* — the source is magnified by a
 * whole number of pixels and only the fractional remainder is smoothed.
 * The `max(_, 1)` guard keeps a canvas smaller than the source from
 * producing a zero or inverted scale.
 */
export function integerScale(
  videoW: number,
  videoH: number,
  canvasW: number,
  canvasH: number,
): [number, number] {
  const f = (c: number, v: number): number => {
    const s = Math.floor(c / v);
    return Number.isFinite(s) ? Math.max(s, 1) : 1;
  };
  return [f(canvasW, videoW), f(canvasH, videoH)];
}

/**
 * Sharp-bilinear tap at a continuous position in intermediate-texel space.
 * Mirrors `sharpSample`.
 *
 * The clamp is applied to the *position*, before it is split into integer
 * and fractional parts. Clamping the floor while taking the fraction from
 * the unclamped position decouples the two: `ipos` is negative at the first
 * output pixel whenever the canvas exceeds the intermediate image, so the
 * wrapped fraction outlived the clamp and the leftmost column rendered as
 * ~90 % of the *second* texel at fill scales in [1,2).
 */
export function sharpSample(
  src: SourceImage,
  iposX: number,
  iposY: number,
  interW: number,
  interH: number,
  sx: number,
  sy: number = sx,
): Rgba {
  const px = clamp(iposX, 0, interW - 1);
  const py = clamp(iposY, 0, interH - 1);
  const baseX = Math.floor(px);
  const baseY = Math.floor(py);
  const fx = px - baseX;
  const fy = py - baseY;

  // Source texels behind the four intermediate neighbours.
  const b0x = Math.floor(baseX / sx);
  const b0y = Math.floor(baseY / sy);
  const b1x = Math.floor(Math.min(baseX + 1, interW - 1) / sx);
  const b1y = Math.floor(Math.min(baseY + 1, interH - 1) / sy);

  const c00 = src.at(b0x, b0y);
  const c10 = src.at(b1x, b0y);
  const c01 = src.at(b0x, b1y);
  const c11 = src.at(b1x, b1y);
  return mix(mix(c00, c10, fx), mix(c01, c11, fx), fy);
}

/**
 * Colour of output pixel (`x`, `y`) — the fragment shader's `main()`,
 * evaluated on the CPU.
 *
 * `sharp = false` is the `smooth` mode (`u_sharp = 0`). `padding` runs the
 * same shader whenever its canvas is not an exact per-axis multiple (and
 * one-tap NEAREST, which this equals, when it is).
 */
export function scalingSamplePixel(
  src: SourceImage,
  x: number,
  y: number,
  canvasW: number,
  canvasH: number,
  sharp = true,
): Rgba {
  const [sx, sy] = sharp
    ? integerScale(src.width, src.height, canvasW, canvasH)
    : [1, 1];
  const interW = src.width * sx;
  const interH = src.height * sy;

  // v_uv at the pixel centre, then into intermediate texel space.
  const iposX = ((x + 0.5) / canvasW) * interW - 0.5;
  const iposY = ((y + 0.5) / canvasH) * interH - 0.5;
  return sharpSample(src, iposX, iposY, interW, interH, sx, sy);
}

/** Build a `SourceImage` from a row-major array of RGBA tuples. */
export function imageFrom(
  width: number,
  height: number,
  texels: readonly Rgba[],
): SourceImage {
  return {
    width,
    height,
    at(x, y) {
      const cx = clamp(Math.round(x), 0, width - 1);
      const cy = clamp(Math.round(y), 0, height - 1);
      return texels[cy * width + cx];
    },
  };
}

/** Greyscale helper: one row of luma values → a 1-row `SourceImage`. */
export function grayRow(values: readonly number[]): SourceImage {
  return imageFrom(
    values.length,
    1,
    values.map((v) => [v, v, v, 1] as Rgba),
  );
}
