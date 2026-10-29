/** @vitest-environment node */
import { describe, expect, it } from "vitest";
import { ConcatAviSource, type Av1ConcatMeta } from "../src/av1-concat-source";
import type { Av1Frame, Av1FrameSource } from "../src/av1-encode";

const meta = (over: Partial<Av1ConcatMeta> = {}): Av1ConcatMeta => ({
  width: 320, height: 200, fpsNum: 10, fpsDen: 1, frameCount: 3,
  hasAudio: false, audioSampleRate: 0, audioChannels: 0, ...over,
});

function fake(m: Av1ConcatMeta, freed: number[], id: number): Av1FrameSource {
  let i = 0;
  return {
    width: m.width, height: m.height, fpsNum: m.fpsNum, fpsDen: m.fpsDen,
    hasAudio: m.hasAudio, audioSampleRate: m.audioSampleRate, audioChannels: m.audioChannels,
    nextFrame(): Av1Frame | null {
      if (i >= m.frameCount) return null;
      const f = { rgba: new Uint8Array(0), pcm: new Uint8Array(0), ptsUs: Math.round((i * 1e6 * m.fpsDen) / m.fpsNum), index: i, keyframe: i === 0 };
      i++;
      return f;
    },
    free() { freed.push(id); },
  };
}

describe("ConcatAviSource", () => {
  it("joins files with their own size, duration and a segment start each", () => {
    const metas = [meta(), meta({ width: 640, height: 400, fpsNum: 20, frameCount: 2 })];
    const freed: number[] = [];
    const src = new ConcatAviSource(metas, (i) => fake(metas[i], freed, i));
    expect([src.width, src.height]).toEqual([640, 400]);
    const frames: Av1Frame[] = [];
    for (let f = src.nextFrame(); f; f = src.nextFrame()) frames.push(f);
    expect(frames.map((f) => [f.width, f.height, f.ptsUs, f.durationUs, f.segmentStart, f.index])).toEqual([
      [320, 200, 0, 100_000, true, 0],
      [320, 200, 100_000, 100_000, false, 1],
      [320, 200, 200_000, 100_000, false, 2],
      [640, 400, 300_000, 50_000, true, 3],
      [640, 400, 350_000, 50_000, false, 4],
    ]);
    expect(freed).toEqual([0, 1]); // each file released as soon as it ends
  });

  it("keeps a downscaled source's coded size instead of the probe's", () => {
    const metas = [meta({ width: 640, height: 400, frameCount: 2 })];
    let i = 0;
    const inner: Av1FrameSource = {
      ...fake(metas[0], [], 0),
      // What `AviFrameSource` emits once an integer scale is applied.
      nextFrame: () =>
        i >= 2
          ? null
          : {
              rgba: new Uint8Array(0),
              pcm: new Uint8Array(0),
              ptsUs: i * 100_000,
              index: i++,
              keyframe: i === 1,
              width: 320,
              height: 200,
            },
    };
    const src = new ConcatAviSource(metas, () => inner);
    expect([src.nextFrame()?.width, src.nextFrame()?.height]).toEqual([320, 200]);
  });

  it("refuses mixed audio layouts", () => {
    expect(() => new ConcatAviSource([meta(), meta({ hasAudio: true, audioSampleRate: 44100, audioChannels: 2 })], () => { throw new Error("x"); })).toThrow(/audio/);
    const a = meta({ hasAudio: true, audioSampleRate: 44100, audioChannels: 2 });
    expect(() => new ConcatAviSource([a, { ...a, audioSampleRate: 22050 }], () => { throw new Error("x"); })).toThrow(/sample rate/);
  });
});
