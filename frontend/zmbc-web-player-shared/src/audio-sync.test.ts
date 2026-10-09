/**
 * Unit tests for the rational-framerate media-time helpers and the A/V resync decision.
 *
 * `resyncFrame` is the guard that stops `AudioPlayer`'s epoch shift from
 * becoming permanent audio/video drift. Its contract matters in both
 * directions, so the cases below pin down when it must stay out of the way as
 * firmly as when it must intervene — a resync that fires during healthy
 * playback would introduce judder, and one that never fires leaves the drift.
 */
import { describe, it, expect } from "vitest";
import {
  MAX_AV_DRIFT_FRAMES,
  audioTimelineSeconds,
  gopAudioOffset,
  resyncFrame,
} from "./audio-sync";
import type { HeaderInfo } from "./decoder";

const header = (num: number, den: number, rate = 48_000): HeaderInfo =>
  ({
    width: 320,
    height: 200,
    framerate_num: num,
    framerate_den: den,
    pixel_format: 0x20,
    compression: 1,
    audio_codec: 3,
    audio_channels: 2,
    audio_sample_rate: rate,
    audio_bits_per_sample: 0,
    flags: 0,
    frame_count: 1000,
    display_aspect_ratio: 0,
  }) as HeaderInfo;

describe("audioTimelineSeconds", () => {
  it("is exact for integer-divisor rates", () => {
    // 30 fps at 48 kHz = 1600 samples/frame exactly.
    expect(audioTimelineSeconds(30, header(30, 1))).toBe(1);
    expect(audioTimelineSeconds(0, header(30, 1))).toBe(0);
  });

  it("uses floor-based rational math so spans never accumulate drift", () => {
    // 29.97 fps: 48000*1001/30000 = 1601.6 samples/frame, so consecutive
    // per-frame spans must differ (1601 then 1602) while the cumulative
    // position stays exactly on the sample the encoder used. This is what lets
    // scheduleGop butt-splice GOPs from absolute media time instead of
    // accumulating rounded per-GOP durations.
    const h = header(30_000, 1001);
    const rate = 48_000;
    const samplesAt = (f: number) => Math.round(audioTimelineSeconds(f, h) * rate);
    expect(samplesAt(1)).toBe(1601);
    expect(samplesAt(2)).toBe(3203);
    // Consecutive frames really do carry different sample counts.
    expect(samplesAt(2) - samplesAt(1)).toBe(1602);
    expect(samplesAt(1) - samplesAt(0)).toBe(1601);
    // And spans tile the timeline exactly, with no accumulated error.
    const mid = audioTimelineSeconds(500, h);
    const end = audioTimelineSeconds(1000, h);
    expect(mid - audioTimelineSeconds(0, h) + (end - mid)).toBeCloseTo(end, 12);
  });

  it("returns 0 for degenerate headers instead of NaN", () => {
    expect(audioTimelineSeconds(10, header(0, 1))).toBe(0);
    expect(audioTimelineSeconds(10, header(30, 1, 0))).toBe(0);
  });
});

describe("gopAudioOffset", () => {
  it("is zero at or before the GOP's first frame", () => {
    expect(gopAudioOffset(30, 30, header(30, 1))).toBe(0);
    expect(gopAudioOffset(10, 30, header(30, 1))).toBe(0);
  });

  it("matches the absolute timeline step for a mid-GOP frame", () => {
    const h = header(30, 1);
    expect(gopAudioOffset(40, 30, h)).toBeCloseTo(10 / 30, 12);
  });
});

describe("resyncFrame", () => {
  const fps = { framerateNum: 30, framerateDen: 1 };

  it("returns the wall-clock target unchanged when there is no audio timeline", () => {
    // Silent files never anchor the timeline; resync must never freeze them.
    expect(
      resyncFrame({ currentFrame: 10, wallTarget: 11, audioPosition: null, ...fps }),
    ).toBe(11);
  });

  it("stays out of the way while audio and video agree", () => {
    // Audio clock says frame 11 too — nothing to correct.
    expect(
      resyncFrame({ currentFrame: 10, wallTarget: 11, audioPosition: 11 / 30, ...fps }),
    ).toBe(11);
  });

  it("tolerates drift up to the threshold without touching pacing", () => {
    const atLimit = (11 + MAX_AV_DRIFT_FRAMES) / 30;
    expect(
      resyncFrame({ currentFrame: 10, wallTarget: 11, audioPosition: atLimit, ...fps }),
    ).toBe(11);
  });

  it("snaps forward to the audio clock once drift exceeds the threshold", () => {
    // The epoch slid forward by ~1s of stalls: audio is at frame 41 while the
    // wall clock still wants 11. Following the wall clock here is what turns a
    // one-off stall into permanent drift.
    expect(
      resyncFrame({ currentFrame: 10, wallTarget: 11, audioPosition: 41 / 30, ...fps }),
    ).toBe(41);
  });

  it("never moves the picture backwards", () => {
    // Audio clock behind the video (e.g. a starved context): hold position
    // rather than rewinding, which looks far worse than letting audio catch up.
    expect(
      resyncFrame({ currentFrame: 100, wallTarget: 101, audioPosition: 5 / 30, ...fps }),
    ).toBe(100);
  });

  it("ignores an implausible audio position", () => {
    expect(
      resyncFrame({ currentFrame: 10, wallTarget: 11, audioPosition: -5, ...fps }),
    ).toBe(11);
    expect(
      resyncFrame({
        currentFrame: 10,
        wallTarget: 11,
        audioPosition: Number.NaN,
        ...fps,
      }),
    ).toBe(11);
  });

  it("falls back to the wall clock for a degenerate framerate", () => {
    expect(
      resyncFrame({
        currentFrame: 10,
        wallTarget: 11,
        audioPosition: 100,
        framerateNum: 0,
        framerateDen: 1,
      }),
    ).toBe(11);
  });

  it("scales the threshold with the framerate, not with wall time", () => {
    // At 70 fps a 3-frame tolerance is ~43 ms; a 20-frame divergence must
    // still trigger even though it is under half a second.
    const fast = { framerateNum: 70, framerateDen: 1 };
    expect(
      resyncFrame({ currentFrame: 10, wallTarget: 11, audioPosition: 31 / 70, ...fast }),
    ).toBe(31);
  });
});
