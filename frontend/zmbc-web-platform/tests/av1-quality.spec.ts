/**
 * AV1 fidelity measurement: encodes a synthetic DOS-style capture (hard-edged
 * 256-colour palette, dithering, a moving sprite) with `encodeAv1Mkv` at several
 * CRFs, decodes each MKV with ffmpeg and reports size, PSNR and the
 * worst per-channel error against the source RGBA, plus the pixel format and
 * colour tags ffprobe sees. A matrix/range mismatch shows up as a PSNR collapse
 * at CRF 0.
 *
 * By default it drives the production path — the bundled wasm rav1e encoder at
 * 10-bit 4:4:4 — so the printed `pix_fmt` is `yuv444p10le`. Set
 * `ZMBC_AV1_WEBCodecs=1` to measure the 8-bit WebCodecs fallback instead.
 *
 * Needs ffmpeg + ffprobe. Not a gate: it prints a table (set `ZMBC_AV1_MAX_ERR`
 * to also fail when the CRF 0 worst-case error exceeds that many levels).
 *
 * Run: `npx playwright test tests/av1-quality.spec.ts`
 * CRFs: `ZMBC_AV1_QS=0,4,8,16,25` (default).
 */
import { test, expect } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

// ZMBC_AV1_AVI=<file> measures real captured frames instead of the synthetic
// picture (ZMBC_AV1_START seconds in, ZMBC_AV1_FRAMES frames; ffmpeg decodes it).
const AVI = process.env.ZMBC_AV1_AVI;
let W = 320;
let H = 200;
const FRAMES = Number(process.env.ZMBC_AV1_FRAMES ?? 60);
let REAL: Buffer | null = null;
if (AVI) {
  const [w, h] = execFileSync("ffprobe", ["-v", "error", "-select_streams", "v:0", "-show_entries",
    "stream=width,height", "-of", "csv=p=0:s=x", `file:${AVI}`]).toString().trim().split("x").map(Number);
  W = w; H = h;
  REAL = execFileSync("ffmpeg", ["-v", "error", "-ss", process.env.ZMBC_AV1_START ?? "0", "-i", `file:${AVI}`,
    "-frames:v", String(FRAMES), "-f", "rawvideo", "-pix_fmt", "rgba", "-"], { maxBuffer: 1 << 30 });
}
const QS = (process.env.ZMBC_AV1_QS ?? "0,4,8,16,25").split(",").map(Number);
const WEBCodecs = process.env.ZMBC_AV1_WEBCodecs === "1";
const OUT = process.env.ZMBC_AV1_OUT ?? "test-results/av1-quality";

function sh(cmd: string, args: string[]): Buffer {
  return execFileSync(cmd, args, { maxBuffer: 1 << 30 });
}

test("AV1 q sweep: size, PSNR, colour tags", async ({ page }) => {
  test.setTimeout(600_000);
  mkdirSync(OUT, { recursive: true });
  await page.goto("/");

  const result = await page.evaluate(
    async ({ W, H, FRAMES, QS, real, webcodecs }) => {
      const mod: any = await import("/src/av1-encode.ts");
      let wasmAv1: any;
      if (!webcodecs) {
        const w: any = await import("/pkg-encoder/zmbc_encoder_wasm.js");
        await w.default();
        wasmAv1 = {
          create: (width: number, height: number, fpsNum: number, fpsDen: number, quantizer: number) => {
            const gop = new w.Av1GopEncoder(width, height, fpsNum, fpsDen, quantizer);
            return {
              pushI444: (y: Uint16Array, u: Uint16Array, v: Uint16Array) => gop.push_i444(y, u, v),
              finish: () => gop.finish(),
              free: () => gop.free(),
            };
          },
        };
      }
      let seed = 12345;
      const rnd = () => ((seed = (seed * 1664525 + 1013904223) >>> 0) / 2 ** 32);
      const palette = Array.from({ length: 256 }, () => [rnd() * 256 | 0, rnd() * 256 | 0, rnd() * 256 | 0]);
      const frames: Uint8Array[] = [];
      const fromB64 = (b: string) => Uint8Array.from(atob(b), (c) => c.charCodeAt(0));
      const realAll = real ? fromB64(real) : null;
      for (let f = 0; f < FRAMES; f++) {
        if (realAll) { frames.push(realAll.subarray(f * W * H * 4, (f + 1) * W * H * 4)); continue; }
        const px = new Uint8Array(W * H * 4);
        for (let y = 0; y < H; y++) {
          for (let x = 0; x < W; x++) {
            let idx: number;
            if (y < 60) idx = (x >> 3) + ((y >> 3) << 5); // palette blocks
            else if (y < 120) idx = ((x + y) & 1) ? 40 : 200; // 1px dither (chroma stress)
            else idx = (x * 255 / W + f) & 255; // scrolling ramp
            const sx = (f * 4) % W;
            if (x >= sx && x < sx + 24 && y >= 140 && y < 164) idx = 255 - ((x + y) & 7); // sprite
            const [r, g, b] = palette[idx & 255];
            const at = (y * W + x) * 4;
            px[at] = r; px[at + 1] = g; px[at + 2] = b; px[at + 3] = 255;
          }
        }
        frames.push(px);
      }
      const toB64 = (u8: Uint8Array) => {
        let s = "";
        for (let i = 0; i < u8.length; i += 0x8000) s += String.fromCharCode(...u8.subarray(i, i + 0x8000));
        return btoa(s);
      };
      const out: any[] = [];
      for (const q of QS) {
        let i = 0;
        const source = {
          width: W, height: H, fpsNum: 30, fpsDen: 1,
          hasAudio: false, audioSampleRate: 0, audioChannels: 0,
          nextFrame() {
            if (i >= FRAMES) return null;
            const idx = i++;
            return { rgba: frames[idx], pcm: new Uint8Array(0), ptsUs: Math.round(idx * 1e6 / 30), index: idx, keyframe: idx % 30 === 0 };
          },
        };
        const t0 = performance.now();
        const r = await mod.encodeAv1Mkv({
          source,
          frameCount: FRAMES,
          crf: q,
          parallelism: 1,
          wasmAv1,
        });
        out.push({ q, ms: performance.now() - t0, mkv: toB64(r.bytes) });
      }
      const all = new Uint8Array(W * H * 4 * FRAMES);
      frames.forEach((f, i) => all.set(f, i * W * H * 4));
      return { src: toB64(all), out };
    },
    { W, H, FRAMES, QS, real: REAL ? REAL.toString("base64") : null, webcodecs: WEBCodecs },
  );

  const src = Buffer.from(result.src, "base64");
  const rows: string[] = ["q | bytes | ms | PSNR dB | max err | tags (prim/trc/matrix/range)"];
  let q0Max = 255;
  for (const o of result.out) {
    const mkv = join(OUT, `q${o.q}.mkv`);
    writeFileSync(mkv, Buffer.from(o.mkv, "base64"));
    const dec = sh("ffmpeg", ["-v", "error", "-i", mkv, "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]);
    let se = 0, max = 0, n = 0;
    const frames = Math.min(FRAMES, Math.floor(dec.length / (W * H * 3)));
    for (let f = 0; f < frames; f++) {
      for (let p = 0; p < W * H; p++) {
        for (let c = 0; c < 3; c++) {
          const d = Math.abs(src[(f * W * H + p) * 4 + c] - dec[(f * W * H + p) * 3 + c]);
          se += d * d; n++; if (d > max) max = d;
        }
      }
    }
    const mse = se / n;
    const psnr = mse === 0 ? Infinity : 10 * Math.log10(255 * 255 / mse);
    const probe = JSON.parse(sh("ffprobe", ["-v", "error", "-select_streams", "v:0", "-show_entries",
      "stream=color_primaries,color_transfer,color_space,color_range,pix_fmt", "-of", "json", mkv]).toString());
    const s = probe.streams?.[0] ?? {};
    rows.push(`${o.q} | ${Buffer.from(o.mkv, "base64").length} | ${Math.round(o.ms)} | ${psnr.toFixed(2)} | ${max} | ${s.color_primaries}/${s.color_transfer}/${s.color_space}/${s.color_range} ${s.pix_fmt} (frames ${frames}/${FRAMES})`);
    if (o.q === Math.min(...QS)) q0Max = max;
  }
  console.log("\n" + rows.join("\n"));

  if (process.env.ZMBC_AV1_MAX_ERR) expect(q0Max).toBeLessThanOrEqual(Number(process.env.ZMBC_AV1_MAX_ERR));
});
