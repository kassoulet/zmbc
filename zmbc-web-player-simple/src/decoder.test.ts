import { describe, it, expect } from "vitest";
import { readFileSync } from "fs";
import { fileURLToPath } from "url";
import { Decoder } from "zmbc-web-player-shared/decoder";

/**
 * Integration test: decode every frame in a GOP-encoded .zmbc fixture
 * and assert that all frames are returned and are visually distinct.
 *
 * This is a regression test for the bug where the web player only
 * displayed keyframes because it conflated per-GOP and per-frame
 * indices in the streaming decoder.
 */
describe("Decoder GOP decoding", () => {
  it("decodes all frames from a single GOP fixture", async () => {
    // Tests use the dev wasm build (pkg-dev) to work around a Node/V8
    // issue with release-optimized wasm-bindgen externref tables.
    const wasmPath = fileURLToPath(
      new URL("../pkg-dev/zmbc_server_bg.wasm", import.meta.url),
    );
    // Compile the module synchronously to avoid a V8/Node bug where async
    // instantiation from a Buffer/ArrayBuffer can misconfigure the externref
    // table and cause `table.grow()` to fail.
    const wasmModule = new WebAssembly.Module(readFileSync(wasmPath));

    const fixturePath = fileURLToPath(
      new URL("../tests/fixtures/gop_3frames.zmbc", import.meta.url),
    );
    const buf = readFileSync(fixturePath);

    const decoder = new Decoder();
    await decoder.initWasm(wasmModule);
    decoder.loadFromArrayBuffer(
      buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength),
    );

    expect(decoder.frameCount).toBe(3);

    const frames: Uint8Array[] = [];
    for (let i = 0; i < decoder.frameCount; i++) {
      frames.push(await decoder.decodeFrame(i));
    }

    // All three frames should be returned.
    expect(frames).toHaveLength(3);

    // Each frame should be the same size (8×8 RGBA = 256 bytes).
    for (const f of frames) {
      expect(f.length).toBe(256);
    }

    // The frames should not be identical (they were generated with
    // distinct pixels).
    const arraysEqual = (a: Uint8Array, b: Uint8Array) => {
      if (a.length !== b.length) return false;
      for (let i = 0; i < a.length; i++) {
        if (a[i] !== b[i]) return false;
      }
      return true;
    };

    expect(arraysEqual(frames[0], frames[1])).toBe(false);
    expect(arraysEqual(frames[1], frames[2])).toBe(false);
    expect(arraysEqual(frames[0], frames[2])).toBe(false);

    // Stronger assertion: the first pixel of each frame follows the
    // deterministic RGB565 pattern used by the fixture generator.
    // Frame f uses raw green value g = f * 32; raw_to_rgba expands it
    // to 8-bit as (g << 2) | (g >> 4).
    const firstPixel = (frame: Uint8Array) => frame.slice(0, 4);
    expect(firstPixel(frames[0])).toEqual(new Uint8Array([0, 0, 0, 255]));
    expect(firstPixel(frames[1])).toEqual(new Uint8Array([0, 32, 0, 255]));
    expect(firstPixel(frames[2])).toEqual(new Uint8Array([0, 65, 0, 255]));
  });
});
