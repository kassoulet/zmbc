// @vitest-environment node
import { describe, expect, it, vi } from "vitest";
import type { DecodedFrame } from "./av1-wasm-decoder";
import { i444ToRgba } from "./av1-wasm-decoder";

const flat = (y: number, u: number, v: number, w = 2, h = 1): DecodedFrame => ({
  width: w,
  height: h,
  stride: w + 2, // padded rows: the converter must honour the stride
  strideUv: w + 2,
  bitDepth: 8,
  planeY: new Uint8Array(h * (w + 2)).fill(y),
  planeU: new Uint8Array(h * (w + 2)).fill(u),
  planeV: new Uint8Array(h * (w + 2)).fill(v),
  timestamp: 0,
});

describe("i444ToRgba (BT.709 full range)", () => {
  it.each([
    ["black", [0, 128, 128], [0, 0, 0]],
    ["white", [255, 128, 128], [255, 255, 255]],
    // What the upload page's rgbaToI444 produces for pure red / green / blue.
    ["red", [54, 99, 255], [255, 0, 0]],
    ["green", [182, 29, 12], [0, 255, 0]],
    ["blue", [18, 255, 117], [0, 0, 255]],
  ])("%s", (_name, [y, u, v], [r, g, b]) => {
    const out = new Uint8Array(8);
    i444ToRgba(flat(y, u, v), out);
    for (let i = 0; i < 2; i++) {
      expect(Math.abs(out[i * 4] - r)).toBeLessThanOrEqual(2);
      expect(Math.abs(out[i * 4 + 1] - g)).toBeLessThanOrEqual(2);
      expect(Math.abs(out[i * 4 + 2] - b)).toBeLessThanOrEqual(2);
      expect(out[i * 4 + 3]).toBe(255);
    }
  });

  it("reduces 10-bit planes to the same picture", () => {
    // The upload encoder lifts 8-bit codes by two bits, so 10-bit white is
    // 1020 and neutral chroma is 512.
    const wide = (y: number, u: number, v: number): DecodedFrame => ({
      ...flat(0, 0, 0),
      bitDepth: 10,
      planeY: new Uint16Array(8).fill(y),
      planeU: new Uint16Array(8).fill(u),
      planeV: new Uint16Array(8).fill(v),
    });
    const out = new Uint8Array(8);
    i444ToRgba(wide(1020, 512, 512), out);
    expect([...out.subarray(0, 4)]).toEqual([255, 255, 255, 255]);
    i444ToRgba(wide(0, 512, 512), out);
    expect([...out.subarray(0, 4)]).toEqual([0, 0, 0, 255]);
  });
});

describe("the wasm VideoDecoder shim", () => {
  /** Stand-in for the worker client: frames come back one per chunk, slowly. */
  async function load() {
    const calls: string[] = [];
    vi.resetModules();
    vi.doMock("./av1-wasm-decoder", () => ({
      Av1WasmDecoderClient: class {
        async init() {
          calls.push("init");
        }
        async decode(_bytes: Uint8Array, timestamp: number) {
          calls.push(`decode ${timestamp}`);
          await new Promise((r) => setTimeout(r, timestamp === 1 ? 20 : 0));
          return { width: 2, height: 1, rgba: new Uint8Array(8), timestamp };
        }
        async flush() {
          calls.push("flush");
        }
        destroy() {
          calls.push("destroy");
        }
      },
    }));
    const { loadAv1WasmVideo } = await import("./av1-wasm-video");
    return { calls, codecs: await loadAv1WasmVideo() };
  }

  it("emits frames in decode order, even when one is slow", async () => {
    const { codecs } = await load();
    const out: number[] = [];
    const dec = new codecs.VideoDecoder({ output: (f) => out.push(f.timestamp), error: (e) => { throw e; } });
    dec.configure({});
    for (const t of [1, 2, 3]) {
      dec.decode(new codecs.EncodedVideoChunk({ type: "key", timestamp: t, data: new Uint8Array(4) }));
    }
    await dec.flush();
    expect(out).toEqual([1, 2, 3]);
  });

  it("drops frames still in flight when reset (a seek)", async () => {
    const { codecs, calls } = await load();
    const out: number[] = [];
    const dec = new codecs.VideoDecoder({ output: (f) => out.push(f.timestamp), error: (e) => { throw e; } });
    dec.configure({});
    dec.decode(new codecs.EncodedVideoChunk({ type: "key", timestamp: 1, data: new Uint8Array(4) }));
    dec.reset();
    dec.configure({});
    dec.decode(new codecs.EncodedVideoChunk({ type: "key", timestamp: 9, data: new Uint8Array(4) }));
    await dec.flush();
    expect(out).toEqual([9]);
    // One init per worker, none repeated by the second configure().
    const inits = calls.filter((c) => c === "init").length;
    expect(inits).toBeGreaterThanOrEqual(1);
    expect(inits).toBeLessThanOrEqual(4);
    expect(calls).toContain("flush");
  });

  it("spreads GOPs over the workers and still emits in order", async () => {
    vi.stubGlobal("navigator", { hardwareConcurrency: 6 });
    try {
      const owners: number[][] = [];
      let instances = 0;
      vi.resetModules();
      vi.doMock("./av1-wasm-decoder", () => ({
        Av1WasmDecoderClient: class {
          readonly id = instances++;
          async init() {}
          async decode(_b: Uint8Array, timestamp: number) {
            owners.push([this.id, timestamp]);
            // Later GOPs on other workers finish first.
            await new Promise((r) => setTimeout(r, timestamp >= 3 ? 0 : 15));
            return { width: 2, height: 1, rgba: new Uint8Array(8), timestamp };
          }
          async flush() {}
          destroy() {}
        },
      }));
      const { loadAv1WasmVideo } = await import("./av1-wasm-video");
      const codecs = await loadAv1WasmVideo();
      const out: number[] = [];
      const dec = new codecs.VideoDecoder({ output: (f) => out.push(f.timestamp), error: (e) => { throw e; } });
      dec.configure({});
      // Two GOPs: key, delta, delta | key, delta, delta.
      [[1, "key"], [2, "delta"], [3, "delta"], [4, "key"], [5, "delta"], [6, "delta"]].forEach(([t, type]) =>
        dec.decode(new codecs.EncodedVideoChunk({ type: type as "key" | "delta", timestamp: t as number, data: new Uint8Array(4) })),
      );
      await dec.flush();
      expect(out).toEqual([1, 2, 3, 4, 5, 6]);
      const worker = (t: number) => owners.find(([, ts]) => ts === t)![0];
      expect(worker(2)).toBe(worker(1));
      expect(worker(3)).toBe(worker(1));
      expect(worker(5)).toBe(worker(4));
      expect(worker(4)).not.toBe(worker(1));
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
