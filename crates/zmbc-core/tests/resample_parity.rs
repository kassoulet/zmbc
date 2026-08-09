//! Cross-language byte-parity fixtures for the shared bilinear resampler.
//!
//! `zmbc-core::resample::resample_bilinear` (Rust) and
//! `zmbc-web-player-shared/src/resample.ts::resampleBilinear` (TS) must
//! produce byte-identical u8 output for the same input — the in-browser
//! grid generator must pixel-match the server AVIF grids. The sRGB
//! transfer functions use `powf`/`Math.pow`, which agree to within 1 ULP
//! but are NOT bit-identical implementations, so parity is enforced, not
//! assumed.
//!
//! Both suites build deterministic inputs from the SAME LCG + case table
//! (the TS mirror lives in
//! `frontend/zmbc-web-player-shared/src/resample-parity.test.ts`) and
//! compare against committed golden outputs in `tests/golden/resample-parity/`
//! (generated from the Rust kernel). If Rust's output ever diverges from
//! its golden — e.g. a future libm/glibc `powf` change — this test fails
//! in CI (`cargo test --workspace`), and the TS side fails locally if a
//! future V8 `Math.pow` changes.
//!
//! If the resampler changed *intentionally*, update BOTH sides first,
//! then regenerate the goldens and re-run both suites:
//!
//!     RESAMPLE_PARITY_WRITE=1 cargo test -p zmbc-core --test resample_parity
//!
//! Do not regenerate goldens to paper over a one-sided change.
//!
//! Cross-platform note: `powf` differs by ≤1 ULP across libm
//! implementations, which normally does not survive the final u8 rounding
//! (verified empirically). If this test ever fails on a NEW platform or
//! libm, it means the divergence DID cross a rounding boundary there —
//! investigate before regenerating goldens; do not treat it as a flake.

use std::path::PathBuf;

use zmbc_core::resample::resample_bilinear;

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
        .join("resample-parity")
}

// ── Deterministic input generator (MUST mirror the TS test) ────────────

/// LCG (Numerical Recipes): `x_{n+1} = (1664525·x_n + 1013904223) mod 2^32`,
/// byte = high byte of `x`. The Rust side uses `wrapping_mul`/`wrapping_add`
/// (u32 wrap-around); the TS side uses `Math.imul` + `>>> 0` — identical
/// arithmetic, so generated inputs are byte-identical across languages.
struct Lcg(u32);

impl Lcg {
    fn new(seed: u32) -> Self {
        Self(seed)
    }
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        self.0
    }
    fn byte(&mut self) -> u8 {
        (self.next() >> 24) as u8
    }
}

/// One parity case: source dims → cell dims (always a 4:1 downscale).
struct Case {
    name: &'static str,
    w: usize,
    h: usize,
    ow: usize,
    oh: usize,
}

const CASES: &[Case] = &[
    Case {
        name: "noise",
        w: 320,
        h: 240,
        ow: 80,
        oh: 60,
    },
    Case {
        name: "stripes",
        w: 160,
        h: 120,
        ow: 40,
        oh: 30,
    },
    Case {
        name: "checker",
        w: 160,
        h: 120,
        ow: 40,
        oh: 30,
    },
    Case {
        name: "gradient",
        w: 160,
        h: 120,
        ow: 40,
        oh: 30,
    },
    // Upscale path (card poster): 20×15 → 80×60, gradient content.
    Case {
        name: "upscale",
        w: 20,
        h: 15,
        ow: 80,
        oh: 60,
    },
];

/// Fill `buf` (sized `case.w × case.h × 4`) with per-axis ramps.
fn fill_gradient(buf: &mut [u8], case: &Case) {
    for y in 0..case.h {
        for x in 0..case.w {
            let o = (y * case.w + x) * 4;
            let xx = (x * 255 / (case.w - 1)) as u8;
            let yy = (y * 255 / (case.h - 1)) as u8;
            buf[o] = xx;
            buf[o + 1] = yy;
            buf[o + 2] = ((xx as u16 + yy as u16) / 2) as u8;
            buf[o + 3] = 255;
        }
    }
}

/// Build the deterministic RGBA input for a case (seed 42).
fn build_input(case: &Case) -> Vec<u8> {
    let mut buf = vec![0u8; case.w * case.h * 4];
    match case.name {
        "noise" => {
            // Dense pseudo-random content: the strongest parity probe.
            let mut lcg = Lcg::new(42);
            for px in buf.chunks_mut(4) {
                px[0] = lcg.byte();
                px[1] = lcg.byte();
                px[2] = lcg.byte();
                px[3] = lcg.byte(); // varied alpha: must NOT be transfer-mapped
            }
        }
        "stripes" => {
            // 2px black / 2px white rows — the linear-light average (~188).
            for y in 0..case.h {
                let c: u8 = if y % 4 < 2 { 0 } else { 255 };
                for x in 0..case.w {
                    let o = (y * case.w + x) * 4;
                    buf[o..o + 4].copy_from_slice(&[c, c, c, 255]);
                }
            }
        }
        "checker" => {
            // 2px checkerboard — 2-D high-frequency content.
            for y in 0..case.h {
                for x in 0..case.w {
                    let on = (y % 4 >= 2) ^ (x % 4 >= 2);
                    let c: u8 = if on { 255 } else { 0 };
                    let o = (y * case.w + x) * 4;
                    buf[o..o + 4].copy_from_slice(&[c, c, c, 255]);
                }
            }
        }
        // Smooth per-axis ramps — blends land on many fractional taps.
        // Shared by "gradient" (downscale) and "upscale" (card poster).
        "gradient" | "upscale" => {
            fill_gradient(&mut buf, case);
        }
        other => panic!("unknown parity case: {other}"),
    }
    buf
}

#[test]
fn resample_parity_goldens() {
    let write = std::env::var_os("RESAMPLE_PARITY_WRITE").is_some();
    if write {
        std::fs::create_dir_all(golden_dir()).expect("create golden dir");
    }
    for case in CASES {
        let input = build_input(case);
        let out = resample_bilinear(
            &input,
            case.w as u32,
            case.h as u32,
            case.ow as u32,
            case.oh as u32,
        );
        assert_eq!(out.len(), case.ow * case.oh * 4);
        let golden = golden_dir().join(format!("{}.rgba", case.name));
        if write {
            std::fs::write(&golden, &out).expect("write golden");
            eprintln!("wrote {}", golden.display());
        } else {
            let expected = std::fs::read(&golden).unwrap_or_else(|e| {
                panic!(
                    "read {}: {e}\n  regenerate with RESAMPLE_PARITY_WRITE=1 cargo test -p zmbc-core --test resample_parity",
                    golden.display()
                )
            });
            assert_eq!(
                out.len(),
                expected.len(),
                "golden size mismatch for '{}'",
                case.name
            );
            let mut diff = 0usize;
            let mut max = 0u8;
            let mut first = None;
            for (i, (&a, &b)) in out.iter().zip(&expected).enumerate() {
                let d = a.abs_diff(b);
                if d > 0 {
                    diff += 1;
                    if first.is_none() {
                        first = Some(i);
                    }
                    if d > max {
                        max = d;
                    }
                }
            }
            assert!(
                diff == 0,
                "Rust resampler diverged from the committed golden for case '{}': {diff} bytes differ (first at byte {first:?}, max |Δ| = {max}) — Rust and TS no longer pixel-match; if the kernel changed intentionally, update BOTH sides then regenerate with RESAMPLE_PARITY_WRITE=1",
                case.name
            );
        }
    }
}
