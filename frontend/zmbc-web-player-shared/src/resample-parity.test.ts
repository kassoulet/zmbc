/**
 * @vitest-environment node
 *
 * Cross-language byte-parity for the bilinear resampler: the TS mirror
 * (`./resample.ts`) must produce byte-identical u8 output to the Rust
 * kernel (`zmbc-core::resample::resample_bilinear`) — the in-browser grid
 * generator must pixel-match the server AVIF grids. The sRGB transfer
 * functions use `Math.pow`/`powf`, which agree to within 1 ULP but are
 * NOT bit-identical implementations, so parity is enforced, not assumed.
 *
 * Both suites build deterministic inputs from the SAME LCG + case table
 * (the Rust mirror lives in `crates/zmbc-core/tests/resample_parity.rs`)
 * and compare against committed golden outputs in
 * `zmbc-core/tests/golden/resample-parity/` (generated from the Rust
 * kernel). The Rust side is CI-enforced (`cargo test --workspace`); this
 * side runs with the shared vitest suite.
 *
 * If the resampler changed *intentionally*, update BOTH sides first,
 * then regenerate the goldens and re-run both suites:
 *
 *     RESAMPLE_PARITY_WRITE=1 cargo test -p zmbc-core --test resample_parity
 *
 * Do not regenerate goldens to paper over a one-sided change.
 *
 * Enforcement: the Rust side is CI-gated via `cargo test --workspace`;
 * this side runs with the shared vitest suite. Note the frontend CI job
 * in `.github/workflows/ci.yml` is currently disabled (`if: false`, since
 * 2026-08-05) — re-enabling it would make this side CI-enforced too.
 */
import { describe, expect, it } from "vitest";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { resampleBilinear } from "./resample";

// Goldens live at <zmbc-repo-root>/crates/zmbc-core/tests/golden/resample-parity/.
function goldenDir(): string {
  // cwd-independent: resolve from this test file's own location
  // (zmbc/frontend/zmbc-web-player-shared/src/ → up 3 = zmbc repo root).
  try {
    const here = fileURLToPath(new URL(".", import.meta.url));
    const rel = join(
      here,
      "..",
      "..",
      "..",
      "crates",
      "zmbc-core",
      "tests",
      "golden",
      "resample-parity",
    );
    if (existsSync(join(rel, "noise.rgba"))) return rel;
  } catch {
    // Vitest's module transform may virtualize import.meta.url — fall
    // back to the package-root cwd convention below.
  }
  const cwd = join(
    process.cwd(),
    "..",
    "..",
    "crates",
    "zmbc-core",
    "tests",
    "golden",
    "resample-parity",
  );
  if (!existsSync(join(cwd, "noise.rgba"))) {
    throw new Error(
      "resample-parity goldens not found; expected the test file's location or the package root as cwd. " +
        "Regenerate with: RESAMPLE_PARITY_WRITE=1 cargo test -p zmbc-core --test resample_parity",
    );
  }
  return cwd;
}

const GOLDEN_DIR = goldenDir();

/**
 * LCG (Numerical Recipes): `x = (1664525·x + 1013904223) mod 2^32`,
 * byte = high byte of `x`. `Math.imul` + `>>> 0` are exact u32
 * wrap-around — identical arithmetic to the Rust `wrapping_mul`/
 * `wrapping_add`, so generated inputs are byte-identical across languages.
 */
class Lcg {
  private x: number;
  constructor(seed: number) {
    this.x = seed >>> 0;
  }
  next(): number {
    this.x = (Math.imul(this.x, 1664525) + 1013904223) >>> 0;
    return this.x;
  }
  byte(): number {
    return (this.next() >>> 24) & 0xff;
  }
}

interface Case {
  name: string;
  w: number;
  h: number;
  ow: number;
  oh: number;
}

const CASES: Case[] = [
  { name: "noise", w: 320, h: 240, ow: 80, oh: 60 },
  { name: "stripes", w: 160, h: 120, ow: 40, oh: 30 },
  { name: "checker", w: 160, h: 120, ow: 40, oh: 30 },
  { name: "gradient", w: 160, h: 120, ow: 40, oh: 30 },
  // Upscale path (card poster): 20×15 → 80×60, gradient content.
  { name: "upscale", w: 20, h: 15, ow: 80, oh: 60 },
];

/** Build the deterministic RGBA input for a case (seed 42). */
function buildInput(c: Case): Uint8ClampedArray {
  const buf = new Uint8ClampedArray(c.w * c.h * 4);
  switch (c.name) {
    case "noise": {
      // Dense pseudo-random content: the strongest parity probe.
      const lcg = new Lcg(42);
      for (let i = 0; i < buf.length; i += 4) {
        buf[i] = lcg.byte();
        buf[i + 1] = lcg.byte();
        buf[i + 2] = lcg.byte();
        buf[i + 3] = lcg.byte(); // varied alpha: must NOT be transfer-mapped
      }
      break;
    }
    case "stripes": {
      // 2px black / 2px white rows — the linear-light average (~188).
      for (let y = 0; y < c.h; y++) {
        const v = y % 4 < 2 ? 0 : 255;
        for (let x = 0; x < c.w; x++) buf.set([v, v, v, 255], (y * c.w + x) * 4);
      }
      break;
    }
    case "checker": {
      // 2px checkerboard — 2-D high-frequency content.
      for (let y = 0; y < c.h; y++) {
        for (let x = 0; x < c.w; x++) {
          const on = (y % 4 >= 2) !== (x % 4 >= 2);
          const v = on ? 255 : 0;
          buf.set([v, v, v, 255], (y * c.w + x) * 4);
        }
      }
      break;
    }
    case "gradient":
    case "upscale": {
      // Smooth per-axis ramps — blends land on many fractional taps.
      // Shared by "gradient" (downscale) and "upscale" (card poster).
      for (let y = 0; y < c.h; y++) {
        for (let x = 0; x < c.w; x++) {
          const xx = Math.floor((x * 255) / (c.w - 1));
          const yy = Math.floor((y * 255) / (c.h - 1));
          buf.set([xx, yy, (xx + yy) >> 1, 255], (y * c.w + x) * 4);
        }
      }
      break;
    }
  }
  return buf;
}

describe("resampler Rust/TS byte-parity", () => {
  for (const c of CASES) {
    it(`matches the Rust-derived golden for '${c.name}'`, () => {
      const src = buildInput(c);
      const out = resampleBilinear(src, c.w, c.h, c.ow, c.oh);
      const expected = new Uint8ClampedArray(readFileSync(join(GOLDEN_DIR, `${c.name}.rgba`)));
      expect(out.length).toBe(expected.length);
      let diff = 0;
      let max = 0;
      for (let i = 0; i < out.length; i++) {
        const d = Math.abs(out[i] - expected[i]);
        if (d > 0) {
          diff++;
          if (d > max) max = d;
        }
      }
      expect(
        diff,
        `'${c.name}': ${diff} bytes differ from the Rust golden (max |Δ| = ${max}) — ` +
          "TS mirror diverged; update both sides and regenerate the goldens",
      ).toBe(0);
    });
  }
});
