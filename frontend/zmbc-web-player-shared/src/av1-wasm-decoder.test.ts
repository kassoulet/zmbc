// @vitest-environment node
/**
 * The dav1d wasm decoder against ffmpeg's own decode of a real 4:4:4 AV1
 * stream: every frame must match its `framemd5` (bit-exact). The module is
 * committed; rebuild it with `wasm-dav1d/build-dav1d-wasm.sh`.
 */
import { describe, expect, it } from "vitest";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { CLUSTER_ID, parseCluster, parseMkvHeader, scanElement } from "./mkv-demux";
import { Av1WasmDecoder, type DecodedFrame } from "./av1-wasm-decoder";

const dir = (name: string) => fileURLToPath(new URL(`../../../testdata/av1/${name}`, import.meta.url));

function videoSamples(bytes: Uint8Array) {
  const header = parseMkvHeader(bytes, bytes.length);
  const out = [];
  for (let pos = header.clustersStart; pos < bytes.length; ) {
    const el = scanElement(bytes, pos);
    if (!el) break;
    if (el.id === CLUSTER_ID) {
      out.push(...parseCluster(bytes.subarray(el.dataStart, el.end), el.dataStart, header.timestampScaleNs));
    }
    pos = el.end;
  }
  return { header, samples: out.filter((s) => s.trackNumber === header.video!.trackNumber) };
}

/** Rows without stride padding, Y then U then V: what ffmpeg's yuv444p frame hashes. */
function packed(f: DecodedFrame) {
  const out = new Uint8Array(f.width * f.height * 3);
  let at = 0;
  for (const [plane, stride] of [[f.planeY, f.stride], [f.planeU, f.strideUv], [f.planeV, f.strideUv]] as const) {
    for (let y = 0; y < f.height; y++) {
      const row = plane.subarray(y * stride, y * stride + f.width);
      // The fixture is 8-bit; a wide frame would need a Uint16Array here.
      out.set(row as Uint8Array, at);
      at += f.width;
    }
  }
  return out;
}

describe("Av1WasmDecoder (dav1d)", () => {
  it("decodes a 4:4:4 stream bit-exactly", async () => {
    const { samples } = videoSamples(new Uint8Array(readFileSync(dir("av1-444.mkv"))));
    const expected = readFileSync(dir("av1-444.framemd5"), "utf8")
      .split("\n")
      .filter((l) => l && !l.startsWith("#"))
      .map((l) => l.split(",").pop()!.trim());
    expect(samples.length).toBe(expected.length);

    const decoder = new Av1WasmDecoder();
    await decoder.init();
    const hashes: string[] = [];
    const stamps: number[] = [];
    for (const s of samples) {
      const f = decoder.decode(s.data, s.timestampNs / 1000);
      if (!f) continue;
      expect(f).toMatchObject({ width: 160, height: 120 });
      hashes.push(createHash("md5").update(packed(f)).digest("hex"));
      stamps.push(f.timestamp);
    }
    decoder.destroy();

    expect(hashes).toEqual(expected);
    expect(stamps).toEqual([...stamps].sort((a, b) => a - b));
  });

  it("refuses a 4:2:0 stream rather than mislabelling its chroma", async () => {
    const { samples } = videoSamples(new Uint8Array(readFileSync(dir("av1-opus.mkv"))));
    const decoder = new Av1WasmDecoder();
    await decoder.init();
    expect(() => decoder.decode(samples[0].data, 0)).toThrow(/4:4:4/);
    decoder.destroy();
  });
});
