/**
 * @vitest-environment node
 *
 * Unit tests for the first-chunk speed decision (`canStreamFromSample`): the
 * player swaps to a local download when the measured rate cannot cover the
 * file's average bitrate plus headroom.
 */
import { describe, expect, it } from "vitest";
import { MIN_SPEED_SAMPLE_MS, STREAM_SPEED_MARGIN, canStreamFromSample } from "./stream-viability";

const MiB = 1024 * 1024;

describe("canStreamFromSample", () => {
  it("streams when the measured rate clears the bitrate and the margin", () => {
    // 1 MiB/s against a 0.5 MiB/s file.
    expect(canStreamFromSample(MiB, 1000, 10 * MiB, 20)).toBe(true);
  });

  it("downloads when the link is slower than the file plays", () => {
    // 0.25 MiB/s against a 0.5 MiB/s file.
    expect(canStreamFromSample(MiB, 4000, 10 * MiB, 20)).toBe(false);
  });

  it("requires the headroom, not just parity", () => {
    // 1 MiB/s measured, exactly the file's rate: within the margin, no.
    expect(canStreamFromSample(1_000_000, 1000, 20_000_000, 20)).toBe(false);
    // Just over the margin streams.
    const needed = (20_000_000 / 20) * STREAM_SPEED_MARGIN;
    expect(canStreamFromSample(needed * 1.01, 1000, 20_000_000, 20)).toBe(true);
  });

  it("does not switch when the whole file already arrived", () => {
    expect(canStreamFromSample(5 * MiB, 4000, 5 * MiB, 20)).toBe(true);
  });

  it("does not judge a link it could not measure", () => {
    expect(canStreamFromSample(0, 1000, 10 * MiB, 20)).toBe(true);
    expect(canStreamFromSample(MiB, 0, 10 * MiB, 20)).toBe(true);
    // File size or runtime unknown (a legacy header without frame_count).
    expect(canStreamFromSample(MiB, 1000, 0, 20)).toBe(true);
    expect(canStreamFromSample(MiB, 1000, 10 * MiB, 0)).toBe(true);
  });

  it("ignores a sample too fast to be meaningful", () => {
    const fast = MIN_SPEED_SAMPLE_MS - 1;
    expect(canStreamFromSample(1000, fast, 100 * MiB, 600)).toBe(true);
  });
});
