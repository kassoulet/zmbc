/**
 * @vitest-environment jsdom
 *
 * Unit tests for `DetailsOverlayController` — the F1 overlay's visibility and
 * data plumbing, extracted from both player views (`OPUS-REVIEW.md` R1,
 * presentation half).
 *
 * The renderer itself is covered by `details-overlay.test.ts`; these cover the
 * wiring that used to be duplicated: toggle behaviour, the render guard, and
 * that the data actually comes from the decoder rather than a hardcoded stub.
 */
import { describe, it, expect, vi, beforeEach } from "vitest";
import {
  DetailsOverlayController,
  type DetailsOverlaySource,
} from "./details-overlay-controller";
import type { HeaderInfo } from "./decoder";

const header: HeaderInfo = {
  width: 320,
  height: 200,
  framerate_num: 30,
  framerate_den: 1,
  pixel_format: 0x20,
  compression: 1,
  audio_codec: 3,
  audio_channels: 2,
  audio_sample_rate: 48_000,
  audio_bits_per_sample: 16,
  flags: 0,
  frame_count: 300,
  display_aspect_ratio: 0,
} as HeaderInfo;

function makeSource(over: Partial<DetailsOverlaySource> = {}) {
  const decoder = {
    getHeader: () => header,
    lastGopWidth: 640,
    lastGopHeight: 480,
    frameCount: 300,
    streaming: true,
    totalGopBlocks: 2,
    currentGopBlock: 0,
    currentGopStartFrame: 0,
    currentGopFrameCount: 255,
    frameQueueLength: 5,
    nextQueueLength: 0,
    lastFrameCacheHit: false,
    audioOnlyPreDecodes: 0,
    gopCacheSize: 1,
    gopCacheBytes: 1024,
    prefetchQueueLength: 0,
    decodedQueueBytes: 2048,
    backgroundDecodesLaunched: 1,
    backgroundDecodesSkipped: 0,
    totalDecodedBlocks: 1,
    bandwidthEstimate: 4096,
  };
  const audio = {
    hasCachedBuffer: false,
    cachedBufferDuration: 0,
    contextState: "running" as AudioContextState,
    hasActiveSource: true,
    timelineDiagnostics: {
      ctxSampleRate: 48_000,
      bufferSampleRate: 48_000,
      rateMismatch: false,
      epochShiftTotal: 0,
      lastLateBy: 0,
      worstBoundaryResidual: 0,
      scheduled: 2,
      duplicateDrops: 0,
      pastDrops: 0,
      anchorPastEndDrops: 0,
    },
  };
  return {
    decoder: decoder as any,
    audio: audio as any,
    decodeTimes: [10, 12],
    decoderLabel: "Web Worker",
    ...over,
  } as DetailsOverlaySource;
}

beforeEach(() => {
  document.body.innerHTML =
    '<div id="details-overlay" style="display:none"></div><div id="viewport"></div>';
});

describe("visibility", () => {
  it("starts hidden and renders nothing", () => {
    const c = new DetailsOverlayController(makeSource());
    expect(c.visible).toBe(false);
    c.render();
    expect(document.getElementById("details-overlay")!.innerHTML).toBe("");
  });

  it("toggles display and renders on show", () => {
    const c = new DetailsOverlayController(makeSource());
    const el = document.getElementById("details-overlay")!;

    c.toggle();
    expect(c.visible).toBe(true);
    expect(el.style.display).toBe("block");
    expect(el.innerHTML).toContain("Resolution");

    c.toggle();
    expect(c.visible).toBe(false);
    expect(el.style.display).toBe("none");
  });

  it("render() is a no-op while hidden, so the play loop can call it freely", () => {
    const source = makeSource();
    const spy = vi.spyOn(source.decoder, "getHeader");
    const c = new DetailsOverlayController(source);
    c.render();
    // Not even the header is read when there is nothing to draw.
    expect(spy).not.toHaveBeenCalled();
  });
});

describe("data plumbing", () => {
  it("reports the per-GOP dimensions, not just the header's", () => {
    const c = new DetailsOverlayController(makeSource());
    c.toggle();
    const html = document.getElementById("details-overlay")!.innerHTML;
    // Multi-res files decode GOPs at their own size; the overlay must show that.
    expect(html).toContain("640 × 480");
    expect(html).toContain("max 320×200");
  });

  it("reads bandwidth from the decoder in every view", () => {
    // simple-player.ts hardcoded 0 here, so its overlay reported no bandwidth
    // while the estimate was maintained a getter away. Extraction fixed it;
    // this pins it so it cannot regress back to a literal.
    const c = new DetailsOverlayController(makeSource());
    c.toggle();
    expect(document.getElementById("details-overlay")!.innerHTML).toContain("4 KB/s");
  });

  it("uses the view's decoder label", () => {
    const c = new DetailsOverlayController(makeSource({ decoderLabel: "Main thread" }));
    c.toggle();
    expect(document.getElementById("details-overlay")!.innerHTML).toContain("Main thread");
  });

  it("renders platform chips only when the view supplies them", () => {
    const withPlatforms = new DetailsOverlayController(
      makeSource({ platforms: ["MS-DOS", "Amiga"] }),
    );
    withPlatforms.toggle();
    let html = document.getElementById("details-overlay")!.innerHTML;
    expect(html).toContain("MS-DOS");
    expect(html).toContain("Amiga");

    document.getElementById("details-overlay")!.innerHTML = "";
    const without = new DetailsOverlayController(makeSource());
    without.toggle();
    html = document.getElementById("details-overlay")!.innerHTML;
    expect(html).not.toContain("Platforms");
  });

  it("calls afterRender so the watch page can redraw its perf plot", () => {
    const afterRender = vi.fn();
    const c = new DetailsOverlayController(makeSource({ afterRender }));
    c.toggle();
    expect(afterRender).toHaveBeenCalledTimes(1);
    c.render();
    expect(afterRender).toHaveBeenCalledTimes(2);
  });
});

describe("failure containment", () => {
  it("swallows a render error rather than taking playback down", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const source = makeSource();
    const c = new DetailsOverlayController(source);
    c.toggle(); // renders once cleanly
    vi.spyOn(source.decoder, "getHeader").mockImplementation(() => {
      throw new Error("boom");
    });

    // Must not throw: the overlay is a diagnostic, not a dependency.
    expect(() => c.render()).not.toThrow();
    expect(warn).toHaveBeenCalledWith("Details overlay render error:", expect.any(Error));
    warn.mockRestore();
  });

  it("does nothing when the overlay element is absent", () => {
    document.body.innerHTML = "";
    const c = new DetailsOverlayController(makeSource());
    expect(() => c.toggle()).not.toThrow();
  });

  it("does nothing before a file is loaded", () => {
    const c = new DetailsOverlayController(makeSource({ decoder: { getHeader: () => null } as any }));
    c.toggle();
    expect(document.getElementById("details-overlay")!.innerHTML).toBe("");
  });
});
