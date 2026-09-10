//! Gamma-correct bilinear RGBA resampling — the shared thumbgrid
//! downscaler.
//!
//! Replaces the duplicated nearest-neighbour `downscale_nn` /
//! `stretch_to_cell` copies that used to live in `zmbc-encoder`,
//! `zmbc-inspect` and `zmbc-worker-sheet` with a single resampler, so
//! small thumbnails of detailed / high-motion content stop aliasing
//! (moire, dropped scanline rows, shimmering) and look representative of
//! the frame they sample.
//!
//! Algorithm: separable two-pass **bilinear** (2-tap tent). The initial
//! kernel was Lanczos3, but for the fixed 160×120 cells over hard
//! demoscene pixel edges Lanczos's negative sinc lobes ring — dark/light
//! halos on sprites, text and 1-px details — and its 6-tap footprint
//! costs ~3× the compute for no visible gain at this scale. Bilinear's
//! tent kernel is monotone (no ringing), cheap, and still fixes the NN
//! artefacts: every output pixel blends the two nearest source pixels
//! instead of dropping 3 of every 4 on a 4× shrink. (Honest caveat:
//! with only 2 taps the anti-aliasing is phase-dependent — detail that
//! sits exactly on the sampling grid averages out (the 2px-stripe
//! test), while off-grid high-frequency content can still alias. That
//! is the accepted trade of a 2-tap kernel at this cell size.) Weights
//! are normalized per output pixel, which keeps a constant input
//! byte-exact (solid colours stay solid) and absorbs the clamped edge
//! taps so borders don't darken. The mapping is centre-aligned —
//! `src = (dst + 0.5) * src_size / dst_size - 0.5` — the same convention
//! the rest of the platform uses, and source indices are clamped
//! (replicate edge pixels).
//!
//! **Gamma (linear-light) blending.** The filter decodes every source
//! pixel from sRGB (IEC 61966-2-1) to linear light *before* the
//! horizontal pass, blends both passes in linear space, and re-encodes
//! to sRGB before returning. Alpha is linear by definition and is never
//! transfer-mapped. Blending in the gamma domain would average *encoded*
//! values, which under-shoots the physically correct light average on
//! high-contrast fine detail: dithered regions and text at Nyquist
//! thumbnail several LSB darker (a 50% black/white mix averages to 128
//! in gamma space vs 188 in linear light; measured on a real capture the
//! switch shifts ~5 LSB mean / 73 LSB worst-case). The sRGB transfer
//! round-trips byte-exactly for all 256 inputs, so solid colours stay
//! byte-exact and the `cell_stretch_*` / `card_poster_*` full-bleed
//! tests are unaffected.
//!
//! The browser generator mirrors this implementation in TS
//! (`zmbc-web-player-shared/src/resample.ts`), so native grids and
//! in-browser grids pixel-match for the same source frame. The transfer
//! functions use `powf` (Rust) / `Math.pow` (TS), which agree to within
//! 1 ULP but are not bit-identical implementations; the rounded u8
//! output has been verified to match on real captures and worst-case
//! synthetic patterns (dense noise, stripes, gradients) and is now kept
//! enforced by the cross-language parity fixtures: `tests/resample_parity.rs`
//! + `zmbc-web-player-shared/src/resample-parity.test.ts` build identical
//! deterministic LCG inputs and compare against committed goldens in
//! `tests/golden/resample-parity/` — regenerate with
//! `RESAMPLE_PARITY_WRITE=1 cargo test -p zmbc-core --test resample_parity`
//! when the kernel changes intentionally (both sides).
//!
//! Cost: the re-encode pass runs one `powf` per output channel (≈3.7M
//! `powf` for a full 64-cell grid, ~0.3–0.7 s) — acceptable for
//! thumbgrid rendering, where the per-cell AVIF encode dominates.

/// Precomputed (weight, source index) taps for one output coordinate.
struct Taps {
    offsets: [usize; 2],
    weights: [f64; 2],
}

/// Build the tap table for output coordinate `dst` when resampling
/// `src_size` → `dst_size` along one axis. Bilinear picks the two source
/// pixels around the mapped centre with weights `1-frac` / `frac`; they
/// sum to 1, so constant regions are preserved exactly and clamped edge
/// taps don't darken the border.
/// Pre-clamps source offsets to valid ranges [0, src_size - 1] as usize.
fn build_taps(src_size: u32, dst_size: u32, dst: u32) -> Taps {
    let center = (dst as f64 + 0.5) * src_size as f64 / dst_size as f64 - 0.5;
    let x0 = center.floor() as i32;
    let frac = center - x0 as f64;
    let max_src = (src_size as i32 - 1).max(0);
    let s0 = x0.clamp(0, max_src) as usize;
    let s1 = (x0 + 1).clamp(0, max_src) as usize;
    Taps {
        offsets: [s0, s1],
        weights: [1.0 - frac, frac],
    }
}

/// sRGB (IEC 61966-2-1) encoded [0, 1] → linear-light [0, 1].
fn srgb_to_linear(e: f64) -> f64 {
    if e <= 0.04045 {
        e / 12.92
    } else {
        ((e + 0.055) / 1.055).powf(2.4)
    }
}

/// Linear-light [0, 1] → sRGB-encoded [0, 1].
///
/// Inputs are clamped to [0, 1] first: negative kernel taps (Lanczos-style
/// ringing — the 2-tap tent here can only overshoot via clamped-edge
/// rounding, but the function is shared with the A/B comparison tooling)
/// can push linear values below black / above white, and `powf` of a
/// negative base with a fractional exponent is NaN. Clamping keeps
/// below-black → 0 and above-white → 255 — the same values the NaN→u8
/// saturation produced, but explicit and warning-free.
fn linear_to_srgb(l: f64) -> f64 {
    if l <= 0.0 {
        0.0
    } else if l >= 1.0 {
        1.0
    } else if l <= 0.0031308 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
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
/// separable two-pass bilinear filter in linear light. Handles both down-
/// and up-scaling (the thumbgrid cell stretch is usually a downscale; the
/// card poster can upscale tiny sources).
///
/// Mirrors the old `downscale_nn` contract:
/// - identity (`out_w == width && out_h == height`) returns a copy;
/// - zero dimensions return an empty buffer.
pub fn resample_bilinear(rgba: &[u8], width: u32, height: u32, out_w: u32, out_h: u32) -> Vec<u8> {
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

    // Decode LUT: 8-bit sRGB → linear light (256 pows, computed once per
    // call — the horizontal pass then just indexes it).
    let mut lin_lut = [0.0f64; 256];
    for (i, v) in lin_lut.iter_mut().enumerate() {
        *v = srgb_to_linear(i as f64 / 255.0);
    }

    // ── Horizontal pass: rgba (w × h) → tmp (ow × h), f64 RGBA ──────
    // RGB channels are stored in LINEAR light; alpha stays raw (linear).
    // Pre-clamped offsets in h_taps eliminate per-pixel clamp calls and inner loop overhead.
    let mut tmp = vec![0f64; ow * h * 4];
    let h_taps: Vec<Taps> = (0..ow)
        .map(|d| build_taps(width, out_w, d as u32))
        .collect();
    for y in 0..h {
        let src_row = &rgba[y * w * 4..(y + 1) * w * 4];
        let dst_row = &mut tmp[y * ow * 4..(y + 1) * ow * 4];
        for (x, taps) in h_taps.iter().enumerate() {
            let s0 = taps.offsets[0];
            let s1 = taps.offsets[1];
            let w0 = taps.weights[0];
            let w1 = taps.weights[1];
            let px0 = &src_row[s0 * 4..s0 * 4 + 4];
            let px1 = &src_row[s1 * 4..s1 * 4 + 4];

            let o = x * 4;
            dst_row[o] = lin_lut[px0[0] as usize] * w0 + lin_lut[px1[0] as usize] * w1;
            dst_row[o + 1] = lin_lut[px0[1] as usize] * w0 + lin_lut[px1[1] as usize] * w1;
            dst_row[o + 2] = lin_lut[px0[2] as usize] * w0 + lin_lut[px1[2] as usize] * w1;
            dst_row[o + 3] = px0[3] as f64 * w0 + px1[3] as f64 * w1;
        }
    }

    // ── Vertical pass: tmp (ow × h) → out (ow × oh), u8 ──────────────
    // RGB channels are encoded back to sRGB; alpha stays linear.
    // Loop structure is ordered by row y (outer) and column x (inner) to access
    // memory contiguously (src_row0, src_row1, dst_row) and minimize tap lookups.
    let mut out = vec![0u8; ow * oh * 4];
    let v_taps: Vec<Taps> = (0..oh)
        .map(|d| build_taps(height, out_h, d as u32))
        .collect();
    for (y, taps) in v_taps.iter().enumerate() {
        let s0 = taps.offsets[0];
        let s1 = taps.offsets[1];
        let w0 = taps.weights[0];
        let w1 = taps.weights[1];

        let src_row0 = &tmp[s0 * ow * 4..(s0 + 1) * ow * 4];
        let src_row1 = &tmp[s1 * ow * 4..(s1 + 1) * ow * 4];
        let dst_row = &mut out[y * ow * 4..(y + 1) * ow * 4];

        for x in 0..ow {
            let p = x * 4;
            let r = src_row0[p] * w0 + src_row1[p] * w1;
            let g = src_row0[p + 1] * w0 + src_row1[p + 1] * w1;
            let b = src_row0[p + 2] * w0 + src_row1[p + 2] * w1;
            let a = src_row0[p + 3] * w0 + src_row1[p + 3] * w1;

            dst_row[p] = to_u8(linear_to_srgb(r) * 255.0);
            dst_row[p + 1] = to_u8(linear_to_srgb(g) * 255.0);
            dst_row[p + 2] = to_u8(linear_to_srgb(b) * 255.0);
            dst_row[p + 3] = to_u8(a);
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A solid colour must survive any resize byte-exact. The sRGB
    /// transfer round-trips exactly for all 256 inputs (verified), so the
    /// decode → blend → encode pipeline keeps a constant input unchanged.
    /// This is the property that keeps the `cell_stretch_*` /
    /// `card_poster_*` full-bleed tests green.
    #[test]
    fn solid_colour_is_preserved_down_and_up() {
        let rgba: [u8; 4] = [10, 20, 30, 255];
        let src = (0..640 * 480).flat_map(|_| rgba).collect::<Vec<_>>();

        // 4:1 downscale.
        let small = resample_bilinear(&src, 640, 480, 160, 120);
        assert_eq!(small.len(), 160 * 120 * 4);
        assert!(small.chunks(4).all(|p| p == &rgba[..]));

        // 10× upscale (tiny source → cell).
        let big = resample_bilinear(&src[..4], 1, 1, 160, 120);
        assert_eq!(big.len(), 160 * 120 * 4);
        assert!(big.chunks(4).all(|p| p == &rgba[..]));
    }

    #[test]
    fn identity_returns_a_copy() {
        let src: [u8; 4] = [7, 8, 9, 255];
        let buf = (0..8 * 8).flat_map(|_| src).collect::<Vec<_>>();
        let out = resample_bilinear(&buf, 8, 8, 8, 8);
        assert_eq!(out, buf);
    }

    #[test]
    fn zero_guards_return_empty() {
        let buf = vec![0u8; 8 * 8 * 4];
        assert!(resample_bilinear(&buf, 8, 8, 0, 4).is_empty());
        assert!(resample_bilinear(&buf, 8, 8, 4, 0).is_empty());
        assert!(resample_bilinear(&[], 0, 0, 4, 4).is_empty());
    }

    /// A high-frequency pattern (2px black / 2px white stripes) downscaled
    /// 4:1 must land on the *linear-light* average everywhere.
    /// Nearest-neighbour would sample one colour per output row (dropped
    /// rows / moiré); bilinear blends the two nearest rows, which on this
    /// pattern are always one black and one white, so every output pixel
    /// is `decode(0)`/`decode(255)` averaged → 0.5 linear → sRGB ≈ 188.
    /// (Blending in the gamma domain would give ~128 — the under-shoot
    /// this filter is deliberately correcting.)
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

        let out = resample_bilinear(&src, w, h, 160, 120);
        assert_eq!(out.len(), 160 * 120 * 4);

        let vals: Vec<u8> = out.chunks(4).map(|p| p[0]).collect();
        let mean = vals.iter().map(|&v| v as f64).sum::<f64>() / vals.len() as f64;
        // Every row holds the 50% duty-cycle linear average (~188), none
        // of the all-black / all-white "dropped row" artefacts NN produces.
        assert!(
            vals.iter().all(|&v| v > 175 && v < 200),
            "all rows must be the linear-light average; min={}, max={}",
            vals.iter().min().unwrap(),
            vals.iter().max().unwrap()
        );
        assert!(
            (mean - 188.0).abs() < 8.0,
            "mean must stay near the 50% linear average; mean={mean}"
        );
    }

    /// A hard red/blue boundary must keep its position under the stretch
    /// mapping (geometry preservation — the full-bleed rule): rows
    /// far from the boundary stay pure (no letterbox bars), and the first
    /// blue row lands at the same place NN put it (src boundary 100 → dst
    /// ~60). Bilinear blends only the two nearest rows, so a single step
    /// edge stays sharp — the blend zone is at most one output row wide —
    /// while the *periodic* content of [`no_aliasing_on_2px_stripes`] is
    /// averaged away. Pure halves round-trip the sRGB transfer exactly.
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

        let out = resample_bilinear(&src, w, h, 160, 120);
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

    /// Alpha (255 everywhere in decoded frames) must survive unchanged —
    /// alpha is linear by definition and is never transfer-mapped.
    #[test]
    fn alpha_is_preserved() {
        let src: [u8; 4] = [0, 0, 0, 255];
        let buf = (0..320 * 240).flat_map(|_| src).collect::<Vec<_>>();
        let out = resample_bilinear(&buf, 320, 240, 160, 120);
        assert!(out.chunks(4).all(|p| p[3] == 255));
    }

    #[test]
    #[ignore]
    fn benchmark_resample_bilinear() {
        let w = 640u32;
        let h = 480u32;
        let src = vec![128u8; (w * h * 4) as usize];
        let start = std::time::Instant::now();
        for _ in 0..100 {
            let _out = resample_bilinear(&src, w, h, 160, 120);
        }
        let duration = start.elapsed();
        println!(
            "\n--- resample_bilinear benchmark (100 iterations 640x480 -> 160x120): {:?} ---",
            duration
        );
    }
}
