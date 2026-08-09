/**
 * Lanczos3 RGBA resampling — browser mirror of
 * `zmbc-core/src/resample.rs`.
 *
 * The native thumbgrid generators (`zmbc-encoder`, `zmbc-inspect`,
 * `zmbc-worker-sheet`) downscale each GOP keyframe into the fixed 4:3
 * thumbgrid cell with the shared Lanczos3 filter in `zmbc-core`. This
 * module is the exact TS port of that filter, so the in-browser grid
 * generator (local files / fallback consumers) pixel-matches the
 * server-generated grids for the same source frame.
 *
 * Separable two-pass Lanczos-3 (windowed sinc, support radius 3):
 * horizontal pass then vertical pass. Weights are normalized per output
 * pixel, which keeps a constant input byte-exact (solid colours stay
 * solid) and absorbs clamped edge taps so borders don't darken. The
 * mapping is centre-aligned — `src = (dst + 0.5) * src_size / dst_size -
 * 0.5` — and source indices are clamped (replicate edge pixels).
 */

const LANCZOS_A = 3;

/** Normalized sinc. */
function sinc(x: number): number {
  if (x === 0) return 1;
  const px = Math.PI * x;
  return Math.sin(px) / px;
}

/** Lanczos windowed sinc: `sinc(x) * sinc(x / a)` for `|x| < a`, else 0. */
function lanczos(x: number): number {
  if (Math.abs(x) >= LANCZOS_A) return 0;
  return sinc(x) * sinc(x / LANCZOS_A);
}

interface Taps {
  offsets: number[];
  weights: number[];
}

/** Build the normalized tap table for output coordinate `dst` when
 *  resampling `srcSize` → `dstSize` along one axis. Tap weights sum to 1,
 *  so constant regions are preserved exactly and clamped edge taps don't
 *  darken the border. */
function buildTaps(srcSize: number, dstSize: number, dst: number): Taps {
  const center = ((dst + 0.5) * srcSize) / dstSize - 0.5;
  const base = Math.floor(center);
  const offsets: number[] = [];
  const weights: number[] = [];
  let wsum = 0;
  // Support radius `a` → 2a taps: base-(a-1) ..= base+a (6 taps for a=3).
  for (let k = -(LANCZOS_A - 1); k <= LANCZOS_A; k++) {
    const srcIdx = base + k;
    const w = lanczos(center - srcIdx);
    offsets.push(srcIdx);
    weights.push(w);
    wsum += w;
  }
  for (let i = 0; i < weights.length; i++) weights[i] /= wsum;
  return { offsets, weights };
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
 * separable two-pass Lanczos3 filter. Handles both down- and up-scaling
 * (the thumbgrid cell stretch is usually a downscale; the card poster can
 * upscale tiny sources).
 *
 * Mirrors the old `downscale_nn` contract:
 * - identity (`outW === width && outH === height`) returns a copy;
 * - zero dimensions return an empty buffer.
 */
export function resampleLanczos3(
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

  // ── Horizontal pass: rgba (w × h) → tmp (ow × h), f64 RGBA ────────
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
        r += rgba[p] * wt;
        g += rgba[p + 1] * wt;
        b += rgba[p + 2] * wt;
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
      out[o] = toU8(r);
      out[o + 1] = toU8(g);
      out[o + 2] = toU8(b);
      out[o + 3] = toU8(a);
    }
  }

  return out;
}
