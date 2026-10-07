/**
 * D9: `flacExceedsGopCeiling` — a raw FLAC GOP's STREAMINFO total-samples
 * field is checked before `decodeAudioData` is asked to allocate it.
 */
import { describe, it, expect } from "vitest";
import { flacExceedsGopCeiling, MAX_GOP_AUDIO_SAMPLE_VALUES } from "./audio";

/** `fLaC` + STREAMINFO block header + 34-byte STREAMINFO with the given
 *  channel count and 36-bit total-samples field. */
function streamInfo(channels: number, totalSamples: number): Uint8Array {
  const b = new Uint8Array(42);
  b.set([0x66, 0x4c, 0x61, 0x43, 0x80, 0, 0, 34]);
  const si = 8;
  b[si + 12] = ((channels - 1) & 0x07) << 1; // rate bits left 0, bps hi bit 0
  b[si + 13] = Math.floor(totalSamples / 2 ** 32) & 0x0f;
  new DataView(b.buffer).setUint32(si + 14, totalSamples >>> 0);
  return b;
}

describe("flacExceedsGopCeiling", () => {
  it("passes a real-sized GOP (4 s stereo at 48 kHz)", () => {
    expect(flacExceedsGopCeiling(streamInfo(2, 4 * 48000))).toBe(false);
  });

  it("passes exactly the ceiling and refuses one sample past it", () => {
    expect(flacExceedsGopCeiling(streamInfo(2, MAX_GOP_AUDIO_SAMPLE_VALUES / 2))).toBe(false);
    expect(flacExceedsGopCeiling(streamInfo(2, MAX_GOP_AUDIO_SAMPLE_VALUES / 2 + 1))).toBe(true);
  });

  it("refuses a 36-bit total far beyond a GOP", () => {
    expect(flacExceedsGopCeiling(streamInfo(8, 2 ** 35))).toBe(true);
  });

  it("lets the legal unknown total (0) and non-FLAC bytes through", () => {
    expect(flacExceedsGopCeiling(streamInfo(2, 0))).toBe(false);
    expect(flacExceedsGopCeiling(new Uint8Array(42))).toBe(false);
  });
});
