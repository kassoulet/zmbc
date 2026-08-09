//! Lanczos3 RGBA resampling — the shared thumbgrid downscaler.
//!
//! Replaces the duplicated nearest-neighbour `downscale_nn` /
//! `stretch_to_cell` copies that used to live in `zmbc-encoder`,
//! `zmbc-inspect` and `zmbc-worker-sheet` with a single high-quality
//! resampler, so small thumbnails of detailed / high-motion content stop
//! aliasing (moire, dropped scanline rows, shimmering) and look
//! representative of the frame they sample.
//!
//! Algorithm: separable two-pass **Lanczos-3** (windowed sinc, support
//! radius 3). Weights are normalized per output pixel, which keeps a
//! constant input byte-exact (solid colours stay solid) and absorbs the
//! clamped edge taps so borders don't darken. The mapping is
//! centre-aligned — `src = (dst + 0.5) * src_size / dst_size - 0.5` —
//! the same convention the rest of the platform uses, and source indices
//! are clamped (replicate edge pixels).
//!
//! The browser generator mirrors this implementation in TS
//! (`zmbc-web-player-shared/src/resample.ts`), so native grids and
//! in-browser grids pixel-match for the same source frame.

use std::f64::consts::PI;

/// Lanczos window support radius (the `a` in the Lanczos kernel). 3 is the
/// standard high-quality choice for both up- and down-scaling.
const LANCZOS_A: f64 = 3.0;

/// Normalized sinc.
fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else {
        let px = PI * x;
        px.sin() / px
    }
}

/// Lanczos windowed sinc: `sinc(x) * sinc(x / a)` for `|x| < a`, else 0.
fn lanczos(x: f64) -> f64 {
    if x.abs() >= LANCZOS_A {
        0.0
    } else {
        sinc(x) * sinc(x / LANCZOS_A)
    }
}

/// Precomputed (weight, source index) taps for one output coordinate.
struct Taps {
    offsets: [i32; 6],
    weights: [f64; 6],
    count: usize,
}

/// Build the normalized tap table for output coordinate `dst` when
/// resampling `src_size` → `dst_size` along one axis. Tap weights are
/// normalized to sum to 1, so constant regions are preserved exactly and
/// clamped edge taps don't darken the border.
fn build_taps(src_size: u32, dst_size: u32, dst: u32) -> Taps {
    let center = (dst as f64 + 0.5) * src_size as f64 / dst_size as f64 - 0.5;
    let base = center.floor() as i32;
    let mut taps = Taps {
        offsets: [0; 6],
        weights: [0.0; 6],
        count: 0,
    };
    let mut wsum = 0.0;
    // Support radius `a` → 2a taps: base-(a-1) ..= base+a (6 taps for a=3).
    for k in -(LANCZOS_A as i32 - 1)..=LANCZOS_A as i32 {
        let src_idx = base + k;
        let w = lanczos(center - src_idx as f64);
        taps.offsets[taps.count] = src_idx;
        taps.weights[taps.count] = w;
        wsum += w;
        taps.count += 1;
    }
    for w in &mut taps.weights[..taps.count] {
        *w /= wsum;
    }
    taps
}

/// Clamp + round a float channel to a `u8`.
///
/// `(v + 0.5).floor()` (round-half-up) — MUST match the TS mirror
/// (`zmbc-web-player-shared/src/resample.ts` `toU8`) so native and
/// browser grids are bit-identical. (`f64::round` rounds half away from
/// zero; `Math.round` rounds half toward +∞ — either would diverge on
/// the rare exactly-`.5` value.)
fn to_u8(v: f64) -> u8 {
    if v <= 0.0 {
        0
    } else if v >= 255.0 {
        255
    } else {
        (v + 0.5).floor() as u8
    }
}

/// Resample an RGBA buffer from `width × height` to `out_w × out_h` with a
/// separable two-pass Lanczos3 filter. Handles both down- and up-scaling
/// (the thumbgrid cell stretch is usually a downscale; the card poster can
/// upscale tiny sources).
///
/// Mirrors the old `downscale_nn` contract:
/// - identity (`out_w == width && out_h == height`) returns a copy;
/// - zero dimensions return an empty buffer.
pub fn resample_lanczos3(rgba: &[u8], width: u32, height: u32, out_w: u32, out_h: u32) -> Vec<u8> {
    if out_w == width && out_h == height {
        return rgba.to_vec();
    }
    if out_w == 0 || out_h == 0 || width == 0 || height == 0 {
        return Vec::new();
    }

    let w = width as usize;
    let h = height as usize;
    let ow = out_w as usize;
    let oh = out_h as usize;

    // ── Horizontal pass: rgba (w × h) → tmp (ow × h), f64 RGBA ──────
    let mut tmp = vec![0f64; ow * h * 4];
    let h_taps: Vec<Taps> = (0..ow)
        .map(|d| build_taps(width, out_w, d as u32))
        .collect();
    for y in 0..h {
        let src_row = &rgba[y * w * 4..(y + 1) * w * 4];
        let dst_row = &mut tmp[y * ow * 4..(y + 1) * ow * 4];
        for (x, taps) in h_taps.iter().enumerate() {
            let mut acc = [0f64; 4];
            for t in 0..taps.count {
                let s = taps.offsets[t].clamp(0, w as i32 - 1) as usize;
                let wt = taps.weights[t];
                let px = &src_row[s * 4..s * 4 + 4];
                acc[0] += px[0] as f64 * wt;
                acc[1] += px[1] as f64 * wt;
                acc[2] += px[2] as f64 * wt;
                acc[3] += px[3] as f64 * wt;
            }
            let o = x * 4;
            dst_row[o] = acc[0];
            dst_row[o + 1] = acc[1];
            dst_row[o + 2] = acc[2];
            dst_row[o + 3] = acc[3];
        }
    }

    // ── Vertical pass: tmp (ow × h) → out (ow × oh), u8 ──────────────
    let mut out = vec![0u8; ow * oh * 4];
    let v_taps: Vec<Taps> = (0..oh)
        .map(|d| build_taps(height, out_h, d as u32))
        .collect();
    for x in 0..ow {
        for (y, taps) in v_taps.iter().enumerate() {
            let mut acc = [0f64; 4];
            for t in 0..taps.count {
                let s = taps.offsets[t].clamp(0, h as i32 - 1) as usize;
                let wt = taps.weights[t];
                let p = (s * ow + x) * 4;
                acc[0] += tmp[p] * wt;
                acc[1] += tmp[p + 1] * wt;
                acc[2] += tmp[p + 2] * wt;
                acc[3] += tmp[p + 3] * wt;
            }
            let o = (y * ow + x) * 4;
            out[o] = to_u8(acc[0]);
            out[o + 1] = to_u8(acc[1]);
            out[o + 2] = to_u8(acc[2]);
            out[o + 3] = to_u8(acc[3]);
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A solid colour must survive any resize byte-exact (normalized
    /// weights sum to 1). This is the property that keeps the
    /// `cell_stretch_*` / `card_poster_*` full-bleed tests green.
    #[test]
    fn solid_colour_is_preserved_down_and_up() {
        let rgba: [u8; 4] = [10, 20, 30, 255];
        let src = (0..640 * 480).flat_map(|_| rgba).collect::<Vec<_>>();

        // 4:1 downscale.
        let small = resample_lanczos3(&src, 640, 480, 160, 120);
        assert_eq!(small.len(), 160 * 120 * 4);
        assert!(small.chunks(4).all(|p| p == &rgba[..]));

        // 10× upscale (tiny source → cell).
        let big = resample_lanczos3(&src[..4], 1, 1, 160, 120);
        assert_eq!(big.len(), 160 * 120 * 4);
        assert!(big.chunks(4).all(|p| p == &rgba[..]));
    }

    #[test]
    fn identity_returns_a_copy() {
        let src: [u8; 4] = [7, 8, 9, 255];
        let buf = (0..8 * 8).flat_map(|_| src).collect::<Vec<_>>();
        let out = resample_lanczos3(&buf, 8, 8, 8, 8);
        assert_eq!(out, buf);
    }

    #[test]
    fn zero_guards_return_empty() {
        let buf = vec![0u8; 8 * 8 * 4];
        assert!(resample_lanczos3(&buf, 8, 8, 0, 4).is_empty());
        assert!(resample_lanczos3(&buf, 8, 8, 4, 0).is_empty());
        assert!(resample_lanczos3(&[], 0, 0, 4, 4).is_empty());
    }

    /// A high-frequency pattern (2px black / 2px white stripes) downscaled
    /// 4:1 must land on mid-grey everywhere. Nearest-neighbour would sample
    /// one colour per output row (dropped rows / moiré); Lanczos averages
    /// the stripe period instead.
    #[test]
    fn no_aliasing_on_2px_stripes() {
        let w = 640u32;
        let h = 480u32;
        let mut src = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            let c: u8 = if (y % 4) < 2 { 0 } else { 255 };
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                src[o..o + 4].copy_from_slice(&[c, c, c, 255]);
            }
        }

        let out = resample_lanczos3(&src, w, h, 160, 120);
        assert_eq!(out.len(), 160 * 120 * 4);

        let vals: Vec<u8> = out.chunks(4).map(|p| p[0]).collect();
        let mean = vals.iter().map(|&v| v as f64).sum::<f64>() / vals.len() as f64;
        // Every row holds a balanced black/white mix (~127.5), none of the
        // all-black / all-white "dropped row" artefacts NN produces.
        assert!(
            vals.iter().all(|&v| v > 100 && v < 155),
            "all rows must be mid-grey; min={}, max={}",
            vals.iter().min().unwrap(),
            vals.iter().max().unwrap()
        );
        assert!(
            (mean - 127.5).abs() < 8.0,
            "mean must stay near the 50% duty cycle; mean={mean}"
        );
    }

    /// A hard red/blue boundary must keep its position under the stretch
    /// mapping (geometry preservation — the full-bleed rule): rows
    /// far from the boundary stay pure (no letterbox bars), and the first
    /// blue row lands at the same place NN put it (src boundary 100 → dst
    /// ~60). Unlike NN, Lanczos averages the *periodic* content around the
    /// edge — proven by [`no_aliasing_on_2px_stripes`] — while a single
    /// step edge stays essentially sharp (the sinc lobes cancel).
    #[test]
    fn hard_boundary_keeps_its_position() {
        // 320×200: top half red, bottom half blue → 160×120 (stretch).
        let w = 320u32;
        let h = 200u32;
        let mut src = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            let c: [u8; 4] = if y < 100 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                src[o..o + 4].copy_from_slice(&c);
            }
        }

        let out = resample_lanczos3(&src, w, h, 160, 120);
        assert_eq!(out.len(), 160 * 120 * 4);
        let px = |x: usize, y: usize| out[(y * 160 + x) * 4..(y * 160 + x) * 4 + 3].to_vec();
        let blue = |p: &[u8]| p[2] > 200 && p[0] < 100;

        // Far from the boundary: pure halves (also proves no letterbox bars).
        assert_eq!(px(80, 0), vec![255, 0, 0]);
        assert_eq!(px(80, 119), vec![0, 0, 255]);
        // The stretch mapping: the red/blue boundary lands at row ≈60
        // (src_y ≈ (y+0.5)·200/120 − 0.5 → 100 at y ≈ 59.8), same as NN.
        let first_blue = (0..120)
            .find(|&y| blue(&px(80, y)))
            .expect("bottom half must be blue");
        assert!(
            (56..=63).contains(&first_blue),
            "boundary must land near row 60, got {first_blue}"
        );
    }

    /// Alpha (255 everywhere in decoded frames) must survive unchanged.
    #[test]
    fn alpha_is_preserved() {
        let src: [u8; 4] = [0, 0, 0, 255];
        let buf = (0..320 * 240).flat_map(|_| src).collect::<Vec<_>>();
        let out = resample_lanczos3(&buf, 320, 240, 160, 120);
        assert!(out.chunks(4).all(|p| p[3] == 255));
    }
}
