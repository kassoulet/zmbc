/**
 * Several video modes in one AV1 MKV, in a real browser: three "files"
 * (320×200 @ 70 fps, 640×400 @ 35 fps, 320×240 @ 25 fps) are fed to
 * `encodeAv1Mkv` as one source, once single-threaded and once with the per-GOP
 * worker pool. ffprobe/ffmpeg then check that the file decodes at each GOP's
 * own size and that the timeline is the sum of the parts.
 *
 * Needs ffmpeg + ffprobe. Run: `npx playwright test tests/av1-multimode.spec.ts`
 */
import { test, expect } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const OUT = "test-results/av1-multimode";

for (const parallelism of [1, 3]) {
  test(`mixed modes, parallelism ${parallelism}`, async ({ page }) => {
    test.setTimeout(240_000);
    mkdirSync(OUT, { recursive: true });
    await page.goto("/");
    const b64 = await page.evaluate(async (parallelism) => {
      const mod: any = await import("/src/av1-encode.ts");
      const files = [
        { w: 320, h: 200, fps: 70, n: 140 },
        { w: 640, h: 400, fps: 35, n: 70 },
        { w: 320, h: 240, fps: 25, n: 50 },
      ];
      const queue = files.flatMap((f, file) => Array.from({ length: f.n }, (_, i) => ({ f, file, i })));
      let at = 0;
      let pts = 0;
      const source = {
        width: 640, height: 400, fpsNum: files[0].fps, fpsDen: 1,
        hasAudio: false, audioSampleRate: 0, audioChannels: 0,
        nextFrame() {
          const it = queue[at];
          if (!it) return null;
          const { w, h, fps } = it.f;
          const rgba = new Uint8Array(w * h * 4);
          for (let p = 0; p < w * h; p++) {
            const x = p % w, y = (p / w) | 0;
            rgba[p * 4] = (x + it.i * 3) & 255; rgba[p * 4 + 1] = (y * 2 + it.file * 80) & 255;
            rgba[p * 4 + 2] = ((x ^ y) + it.i) & 255; rgba[p * 4 + 3] = 255;
          }
          const durationUs = Math.round(1e6 / fps);
          const frame = { rgba, pcm: new Uint8Array(0), ptsUs: pts, index: at++, keyframe: false, width: w, height: h, durationUs, segmentStart: it.i === 0 };
          pts += durationUs;
          return frame;
        },
      };
      const r = await mod.encodeAv1Mkv({ source, frameCount: queue.length, parallelism });
      let s = "";
      for (let i = 0; i < r.bytes.length; i += 0x8000) s += String.fromCharCode(...r.bytes.subarray(i, i + 0x8000));
      return btoa(s);
    }, parallelism);

    const mkv = join(OUT, `p${parallelism}.mkv`);
    writeFileSync(mkv, Buffer.from(b64, "base64"));
    const probe = JSON.parse(execFileSync("ffprobe", ["-v", "error", "-select_streams", "v:0", "-show_entries",
      "frame=width,height,pts_time,key_frame", "-of", "json", mkv]).toString());
    const frames: any[] = probe.frames;
    expect(frames.length).toBe(260);
    const sizes = [...new Set(frames.map((f) => `${f.width}x${f.height}`))];
    expect(sizes.sort()).toEqual(["320x200", "320x240", "640x400"]);
    // Sizes arrive as three contiguous runs, each opening on a keyframe.
    const runs = frames.reduce((acc: any[], f, i) => {
      const k = `${f.width}x${f.height}`;
      if (!acc.length || acc[acc.length - 1].k !== k) acc.push({ k, n: 0, key: f.key_frame === 1 || i === 0 });
      acc[acc.length - 1].n++;
      return acc;
    }, []);
    expect(runs.map((r: any) => [r.k, r.n])).toEqual([["320x200", 140], ["640x400", 70], ["320x240", 50]]);
    expect(runs.every((r: any) => r.key)).toBe(true);
    const last = Number(frames[frames.length - 1].pts_time);
    expect(last).toBeGreaterThan(5.9); // 2 s + 2 s + 2 s − one frame
    expect(last).toBeLessThan(6.1);
  });
}
