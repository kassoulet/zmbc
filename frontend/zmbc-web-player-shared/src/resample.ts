/**
 * Gamma-correct bilinear RGBA resampling — browser mirror of
 * `zmbc-core/src/resample.rs`.
 *
 * The native thumbgrid generators (`zmbc-encoder`, `zmbc-inspect`,
 * `zmbc-worker-sheet`) downscale each GOP keyframe into the fixed 4:3
 * thumbgrid cell with the shared bilinear filter in `zmbc-core`. This
 * module is the exact TS port of that filter, so the in-browser grid
 * generator (local files / fallback consumers) pixel-matches the
 * server-generated grids for the same source frame.
 *
 * Separable two-pass bilinear (2-tap tent): horizontal pass then vertical
 * pass. The initial kernel was Lanczos3, but for the fixed 160×120
 * cells over hard demoscene pixel edges Lanczos's negative sinc lobes
 * ring — halos on sprites, text and 1-px details — and its 6-tap
 * footprint costs ~3× the compute for no visible gain at this scale.
 * Bilinear is monotone (no ringing), cheap, and still fixes the NN
 * artefacts: every output pixel blends the two nearest source pixels
 * instead of dropping 3 of every 4 on a 4× shrink. (Honest caveat: with
 * only 2 taps the anti-aliasing is phase-dependent — detail that sits
 * exactly on the sampling grid averages out (the 2px-stripe test), while
 * off-grid high-frequency content can still alias. That is the accepted
 * trade of a 2-tap kernel at this cell size.) Weights are
 * normalized per output pixel, which keeps a constant input byte-exact
 * (solid colours stay solid) and absorbs clamped edge taps so borders
 * don't darken. The mapping is centre-aligned — `src = (dst + 0.5) *
 * src_size / dst_size - 0.5` — and source indices are clamped (replicate
 * edge pixels).
 *
 * **Gamma (linear-light) blending.** Pixels are decoded from sRGB
 * (IEC 61966-2-1) to linear light before the horizontal pass, blended in
 * linear space, and re-encoded to sRGB before returning — matching the
 * Rust kernel. Alpha is linear and is never transfer-mapped. The
 * transfer functions use `Math.pow` (this file) / `powf` (Rust), which
 *  agree to within 1 ULP but are not bit-identical implementations; the
 *  rounded u8 output is kept byte-identical by the cross-language parity
 *  fixtures (`src/resample-parity.test.ts` + `zmbc-core/tests/resample_parity.rs`,
 *  goldens in `zmbc-core/tests/golden/resample-parity/`), and the
 *  in-browser generator's gamma behavior is pinned end-to-end in
 *  `thumbnail-grid.test.ts` (stripes/checker → ~188, solid byte-exact,
 *  alpha linear).
 */

interface Taps {
  offsets: number[];
  weights: number[];
}

/** Build the tap table for output coordinate `dst` when resampling
 *  `srcSize` → `dstSize` along one axis. Bilinear picks the two source
 *  pixels around the mapped centre with weights `1-frac` / `frac`; they
 *  sum to 1, so constant regions are preserved exactly and clamped edge
 *  taps don't darken the border. */
function buildTaps(srcSize: number, dstSize: number, dst: number): Taps {
  const center = ((dst + 0.5) * srcSize) / dstSize - 0.5;
  const x0 = Math.floor(center);
  const frac = center - x0;
  return { offsets: [x0, x0 + 1], weights: [1 - frac, frac] };
}

/** sRGB (IEC 61966-2-1) encoded [0, 1] → linear-light [0, 1]. */
function srgbToLinear(e: number): number {
  return e <= 0.04045 ? e / 12.92 : Math.pow((e + 0.055) / 1.055, 2.4);
}

/** Linear-light [0, 1] → sRGB-encoded [0, 1]. Inputs are clamped to
 *  [0, 1] first (negative kernel taps can overshoot below black / above
 *  white, and `Math.pow` of a negative base is NaN) — below-black → 0,
 *  above-white → 255, matching the Rust kernel. */
function linearToSrgb(l: number): number {
  if (l <= 0) return 0;
  if (l >= 1) return 1;
  return l <= 0.0031308 ? l * 12.92 : 1.055 * Math.pow(l, 1 / 2.4) - 0.055;
}

/** Clamp + round a float channel to a u8.
 *  `Math.floor(v + 0.5)` (round-half-up) MUST match the Rust original
 *  (`zmbc-core/src/resample.rs` `to_u8`) so browser and native grids are
 *  bit-identical. `Math.round` rounds half toward +∞, Rust `f64::round`
 *  half away from zero — either would diverge on the rare exactly-`.5`
 *  value. */
function toU8(v: number): number {
  if (v <= 0) return 0;
  if (v >= 255) return 255;
  return Math.floor(v + 0.5);
}

/**
 * Resample an RGBA buffer from `width × height` to `outW × outH` with a
 * separable two-pass bilinear filter in linear light. Handles both down-
 * and up-scaling (the thumbgrid cell stretch is usually a downscale; the
 * card poster can upscale tiny sources).
 *
 * Mirrors the old `downscale_nn` contract:
 * - identity (`outW === width && outH === height`) returns a copy;
 * - zero dimensions return an empty buffer.
 */
export function resampleBilinear(
  rgba: Uint8ClampedArray,
  width: number,
  height: number,
  outW: number,
  outH: number,
): Uint8ClampedArray<ArrayBuffer> {
  if (outW === width && outH === height) return new Uint8ClampedArray(rgba);
  if (outW === 0 || outH === 0 || width === 0 || height === 0) {
    return new Uint8ClampedArray(0);
  }

  // Decode LUT: 8-bit sRGB → linear light (256 pows, computed once per
  // call — the horizontal pass then just indexes it).
  const linLut = new Float64Array(256);
  for (let i = 0; i < 256; i++) linLut[i] = srgbToLinear(i / 255);

  // ── Horizontal pass: rgba (w × h) → tmp (ow × h), f64 RGBA ────────
  // RGB channels are stored in LINEAR light; alpha stays raw (linear).
  const tmp = new Float64Array(outW * height * 4);
  const hTaps: Taps[] = [];
  for (let d = 0; d < outW; d++) hTaps.push(buildTaps(width, outW, d));

  for (let y = 0; y < height; y++) {
    const srcRow = y * width * 4;
    const dstRow = y * outW * 4;
    for (let x = 0; x < outW; x++) {
      const taps = hTaps[x];
      let r = 0;
      let g = 0;
      let b = 0;
      let a = 0;
      for (let t = 0; t < taps.offsets.length; t++) {
        const s = Math.min(Math.max(taps.offsets[t], 0), width - 1);
        const wt = taps.weights[t];
        const p = srcRow + s * 4;
        r += linLut[rgba[p]] * wt;
        g += linLut[rgba[p + 1]] * wt;
        b += linLut[rgba[p + 2]] * wt;
        a += rgba[p + 3] * wt;
      }
      const o = dstRow + x * 4;
      tmp[o] = r;
      tmp[o + 1] = g;
      tmp[o + 2] = b;
      tmp[o + 3] = a;
    }
  }

  // ── Vertical pass: tmp (ow × h) → out (ow × oh), u8 ───────────────
  // RGB channels are encoded back to sRGB; alpha stays linear.
  const out = new Uint8ClampedArray(outW * outH * 4);
  const vTaps: Taps[] = [];
  for (let d = 0; d < outH; d++) vTaps.push(buildTaps(height, outH, d));

  for (let x = 0; x < outW; x++) {
    for (let y = 0; y < outH; y++) {
      const taps = vTaps[y];
      let r = 0;
      let g = 0;
      let b = 0;
      let a = 0;
      for (let t = 0; t < taps.offsets.length; t++) {
        const s = Math.min(Math.max(taps.offsets[t], 0), height - 1);
        const wt = taps.weights[t];
        const p = s * outW * 4 + x * 4;
        r += tmp[p] * wt;
        g += tmp[p + 1] * wt;
        b += tmp[p + 2] * wt;
        a += tmp[p + 3] * wt;
      }
      const o = (y * outW + x) * 4;
      out[o] = toU8(linearToSrgb(r) * 255);
      out[o + 1] = toU8(linearToSrgb(g) * 255);
      out[o + 2] = toU8(linearToSrgb(b) * 255);
      out[o + 3] = toU8(a);
    }
  }

  return out;
}
