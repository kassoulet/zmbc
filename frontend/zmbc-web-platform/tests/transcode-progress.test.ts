/**
 * Transcode progress mapping.
 *
 * The upload page used to show one blended percentage, which lied about a
 * `.zmbc` transcode: the Opus pre-pass runs at roughly playback speed and the
 * video pass recompresses every frame, so an even split put the bar at 50%
 * seconds into an encode that then ran for minutes. `streamProgressFor` turns
 * the worker's per-pass fraction into two labelled readouts; these tests pin
 * which pass each phase belongs to and that a pass which never runs (FLAC's
 * audio, the AV1 path's) has no readout at all.
 */

import { describe, expect, it } from "vitest";
import { progressPct, streamProgressFor, type EncodeProgressMessage } from "../src/transcode-progress";

const opus = { audioCodec: "opus", compression: "zstd" } as const;
const flac = { audioCodec: "flac", compression: "zstd" } as const;

describe("streamProgressFor", () => {
  it("puts the Opus pre-pass on the audio readout only", () => {
    const msg: EncodeProgressMessage = { phase: "audio", progress: 0.025, phaseProgress: 0.5 };
    const view = streamProgressFor(msg, opus);
    expect(view.audio).toBe(0.5);
    // The video pass has not started: it must not borrow the audio's progress.
    expect(view.video).toBe(0);
    expect(view.text).toBe("Encoding audio (Opus)…");
    expect(view.audioLabel).toBe("Audio · Opus");
    expect(view.videoLabel).toBe("Video · ZMBV → zstd");
  });

  it("holds the audio readout at 100% once the video pass is running", () => {
    const view = streamProgressFor(
      { phase: "mux", progress: 0.5, phaseProgress: 0.47 },
      opus,
    );
    expect(view.audio).toBe(1);
    expect(view.video).toBeCloseTo(0.47, 5);
    expect(view.text).toBe("Encoding video…");
  });

  it("reports no audio pass for FLAC, whose audio is encoded with the video", () => {
    const view = streamProgressFor(
      { phase: "mux", progress: 0.47, phaseProgress: 0.47 },
      flac,
    );
    expect(view.audio).toBeNull();
    expect(view.videoLabel).toBe("Video · ZMBV → zstd");
    expect(view.audioLabel).toContain("FLAC");
  });

  it("reports no audio pass for a silent capture, whatever the codec setting", () => {
    // Opus over an AVI with no audio chunks fails the whole transcode, so the
    // portal asks for the no-audio path; the readout must not promise an
    // audio bar that will never move.
    const view = streamProgressFor(
      { phase: "mux", progress: 0.3, phaseProgress: 0.3 },
      { audioCodec: "none", compression: "zstd" },
    );
    expect(view.audio).toBeNull();
    expect(view.audioLabel).toBe("Audio · none in the source");
    expect(view.video).toBeCloseTo(0.3, 5);
  });

  it("labels the browser AV1 rendition, and says when it runs on wasm", () => {
    const view = streamProgressFor(
      { phase: "av1", progress: 0.45, phaseProgress: 0.5 },
      { ...opus, av1: true, wasmAv1: true },
    );
    expect(view.video).toBe(0.5);
    // `progress` is the whole transcode (video+mux); the readout is the pass.
    expect(view.video).not.toBe(0.45);
    expect(view.videoLabel).toBe("Video · AV1 (WASM)");
    // AV1 muxes its Opus track inside the encode: no separate audio pass.
    expect(view.audio).toBeNull();
    expect(view.text).toBe("Encoding AV1…");
  });

  it("shows the integer-scale scan as video work with no audio yet", () => {
    const view = streamProgressFor(
      { phase: "scan", progress: 0.3, phaseProgress: 0.3 },
      { ...opus, av1: true },
    );
    expect(view.video).toBeCloseTo(0.3, 5);
    expect(view.audio).toBeNull();
    expect(view.text).toBe("Detecting integer scaling…");
  });

  it("falls back to the overall fraction for a worker that sends no phase fraction", () => {
    const view = streamProgressFor({ phase: "mux", progress: 0.62 }, opus);
    expect(view.video).toBeCloseTo(0.62, 5);
  });

  it("clamps nonsense fractions instead of producing a negative or >100% bar", () => {
    const over = streamProgressFor({ phase: "mux", progress: 2, phaseProgress: 2 }, opus);
    expect(over.video).toBe(1);
    const broken = streamProgressFor(
      { phase: "audio", progress: 0, phaseProgress: Number.NaN },
      opus,
    );
    expect(broken.audio).toBe(0);
  });
});

describe("progressPct", () => {
  it("rounds a fraction to the number shown beside the bar", () => {
    expect(progressPct(0.424)).toBe(42);
    expect(progressPct(1)).toBe(100);
    expect(progressPct(-1)).toBe(0);
  });
});
