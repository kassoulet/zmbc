/**
 * @vitest-environment node
 *
 * Unit tests for the shared details-overlay HTML builder.
 *
 * `buildDetailsOverlayHTML()` is a pure function that takes structured data
 * and returns an HTML string. All tests verify the rendered HTML content
 * via string matching (`.toContain()`, `.toMatch()`) — no DOM parsing
 * needed.
 */
import { describe, expect, it } from "vitest";
import {
  audioTimelineRows,
  buildDetailsOverlayHTML,
  type DetailsOverlayData,
} from "./details-overlay";
import type { AudioTimelineDiagnostics } from "./audio";

/** Factory for default DetailsOverlayData — tests override only the
 *  fields they care about. */
function makeData(overrides?: Partial<DetailsOverlayData>): DetailsOverlayData {
  return {
    header: {
      width: 640,
      height: 480,
      framerate_num: 30000,
      framerate_den: 1001,
      pixel_format: 0x10, // RGB565
      compression: 1,     // Zstd
      audio_codec: 1,     // FLAC
      audio_channels: 2,
      audio_sample_rate: 48000,
      audio_bits_per_sample: 16,
      flags: 0,
      frame_count: 1000,
      gop_count: 40,
      display_aspect_ratio: 0, // square
    },
    dimW: 640,
    dimH: 480,
    frameCount: 1000,
    streaming: true,
    decoderLabel: "WASM (stateful)",
    vpW: 1280,
    vpH: 720,
    totalGopBlocks: 1,
    currentGopBlock: 0,
    currentGopStartFrame: 0,
    currentGopFrameCount: 256,
    decodeTimes: [8.5, 7.2, 9.1, 6.8, 8.0],
    frameQueueLen: 12,
    nextQueueLen: 256,
    cacheHit: true,
    hasCachedAudio: true,
    cachedAudioDuration: 4.3,
    audioContextState: "running",
    audioSourceActive: true,
    gopCacheSize: 0,
    gopCacheBytes: 0,
    prefetchQueueLen: 0,
    decodedQueueBytes: 0,
    bgDecodesLaunched: 0,
    bgDecodesSkipped: 0,
    totalDecodedBlocks: 0,
    bandwidthEstimate: 0,
    ...overrides,
  };
}

// ═══════════════════════════════════════════════════════════════════════
// Section: Platforms (optional — only rendered when platforms provided)
// ═══════════════════════════════════════════════════════════════════════

describe("Platforms section", () => {
  it("shows every platform as its own chip", () => {
    const html = buildDetailsOverlayHTML(makeData({ platforms: ["MS-DOS", "Amiga"] }));
    expect(html).toContain("Platforms");
    expect(html).toContain("MS-DOS");
    expect(html).toContain("Amiga");
    expect(html.match(/<span class="details-platform-chip">/g)!.length).toBe(2);
  });

  it("dedupes duplicate platforms", () => {
    const html = buildDetailsOverlayHTML(makeData({ platforms: ["Amiga", "Amiga", "MS-DOS"] }));
    expect(html.match(/<span class="details-platform-chip">/g)!.length).toBe(2);
  });

  it("escapes platform names", () => {
    const html = buildDetailsOverlayHTML(makeData({ platforms: ["<script>alert(1)</script>"] }));
    expect(html).toContain("&lt;script&gt;");
    expect(html).not.toContain("<script>alert(1)</script>");
  });

  it("omits the Platforms section when no platforms are provided", () => {
    const html = buildDetailsOverlayHTML(makeData());
    expect(html).not.toContain("Platforms");
    expect(html).not.toContain("details-platform-chip");
  });

  it("omits the Platforms section when platforms is empty", () => {
    const html = buildDetailsOverlayHTML(makeData({ platforms: [] }));
    expect(html).not.toContain("Platforms");
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Section: Video
// ═══════════════════════════════════════════════════════════════════════

describe("Video section", () => {
  it("shows resolution", () => {
    const html = buildDetailsOverlayHTML(makeData());
    expect(html).toContain("640 × 480");
  });

  it("shows the multi-res note when dims differ from header dims", () => {
    const html = buildDetailsOverlayHTML(makeData({ dimW: 320, dimH: 240 }));
    expect(html).toContain("320 × 240");
    expect(html).toContain("(max 640×480)");
  });

  it("omits the multi-res note when dims match header dims", () => {
    const html = buildDetailsOverlayHTML(makeData());
    expect(html).toContain("640 × 480");
    expect(html).not.toContain("(max");
  });

  it("shows framerate as num/den and floating-point Hz", () => {
    const html = buildDetailsOverlayHTML(makeData());
    expect(html).toContain("30000 / 1001");
    expect(html).toContain("(29.9700 Hz)");
  });

  it("shows pixel format label via format-helpers", () => {
    const html = buildDetailsOverlayHTML(makeData({
      header: { ...makeData().header, pixel_format: 0x08 },
    }));
    expect(html).toContain("pal8 (8-bit indexed)");
  });

  it("shows compression label", () => {
    const html = buildDetailsOverlayHTML(makeData({
      header: { ...makeData().header, compression: 0 },
    }));
    expect(html).toContain("Zlib");
  });

  it("shows audio details when audio_codec is not 0", () => {
    const html = buildDetailsOverlayHTML(makeData({
      header: { ...makeData().header, audio_codec: 3, audio_channels: 1, audio_sample_rate: 44100, audio_bits_per_sample: 16 },
    }));
    expect(html).toContain("Opus");
    expect(html).toContain("1ch");
    expect(html).toContain("44100 Hz");
    expect(html).toContain("16 bit");
  });

  it("shows 'None' for audio when audio_codec is 0", () => {
    const html = buildDetailsOverlayHTML(makeData({
      header: { ...makeData().header, audio_codec: 0 },
    }));
    expect(html).toContain("None");
    // The Cache section always has "Audio FLAC" as a label, so we don't
    // assert absence of "FLAC" — instead verify the audio DETAIL line
    // (which would show "FLAC · 2ch · 48000 Hz · 16 bit") isn't present.
    expect(html).not.toContain(" · 2ch ·");
    expect(html).not.toContain(" · 48000 Hz");
  });

  it("shows frame count", () => {
    const html = buildDetailsOverlayHTML(makeData({ frameCount: 500 }));
    expect(html).toContain("500");
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Section: Stream
// ═══════════════════════════════════════════════════════════════════════

describe("Stream section", () => {
  it("shows streaming mode when streaming is true", () => {
    const html = buildDetailsOverlayHTML(makeData({ streaming: true }));
    expect(html).toContain("Streaming (range-request)");
  });

  it("shows full-file mode when streaming is false", () => {
    const html = buildDetailsOverlayHTML(makeData({ streaming: false }));
    expect(html).toContain("Full-file");
  });

  it("shows decoder label", () => {
    const html = buildDetailsOverlayHTML(makeData({ decoderLabel: "Pre-chunked (fallback)" }));
    expect(html).toContain("Pre-chunked (fallback)");
  });

  it("shows viewport dimensions", () => {
    const html = buildDetailsOverlayHTML(makeData({ vpW: 1920, vpH: 1080 }));
    expect(html).toContain("1920 × 1080 px");
  });

  it("shows GOP width and GOP height", () => {
    const html = buildDetailsOverlayHTML(makeData({ dimW: 640, dimH: 480 }));
    expect(html).toContain("GOP Width");
    expect(html).toContain("640 px");
    expect(html).toContain("GOP Height");
    expect(html).toContain("480 px");
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Section: GOP (only when totalGopBlocks > 1)
// ═══════════════════════════════════════════════════════════════════════

describe("GOP section", () => {
  it("shows GOP block index when totalGopBlocks > 1", () => {
    const html = buildDetailsOverlayHTML(makeData({
      totalGopBlocks: 5,
      currentGopBlock: 2,
      currentGopStartFrame: 768,
      currentGopFrameCount: 256,
    }));
    expect(html).toContain("Block");
    expect(html).toContain("3 / 5"); // 1-indexed display: current + 1
    expect(html).toContain("Frame range");
    expect(html).toContain("769"); // start frame + 1 (1-indexed)
    expect(html).toContain("1024"); // 768 + 256
    expect(html).toContain("(256 frames)");
  });

  it("omits GOP section when totalGopBlocks is 1", () => {
    const html = buildDetailsOverlayHTML(makeData({ totalGopBlocks: 1 }));
    expect(html).not.toContain("class=\"details-section-title\">GOP");
  });

  it("omits GOP section when totalGopBlocks is 0", () => {
    const html = buildDetailsOverlayHTML(makeData({ totalGopBlocks: 0 }));
    expect(html).not.toContain("class=\"details-section-title\">GOP");
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Section: Performance
// ═══════════════════════════════════════════════════════════════════════

describe("Performance section", () => {
  it("shows the latest decode time", () => {
    const html = buildDetailsOverlayHTML(makeData({ decodeTimes: [5.5, 6.0, 7.2] }));
    expect(html).toContain("7.2 ms");
  });

  it("shows '0.0 ms' when decodeTimes is empty", () => {
    const html = buildDetailsOverlayHTML(makeData({ decodeTimes: [] }));
    expect(html).toContain("0.0 ms");
  });

  it("estimates rolling FPS from decode time average", () => {
    // Average of [5, 5, 5] = 5 ms → 1000/5 = 200 FPS
    const html = buildDetailsOverlayHTML(makeData({ decodeTimes: [5, 5, 5] }));
    expect(html).toContain("200.0");
  });

  it("shows '-' for FPS when there are fewer than 2 samples", () => {
    const html = buildDetailsOverlayHTML(makeData({ decodeTimes: [] }));
    expect(html).toContain("<span class=\"details-value\">-</span>"); // FPS row
  });

  it("shows '-' for FPS when average decode time is 0", () => {
    const html = buildDetailsOverlayHTML(makeData({ decodeTimes: [0, 0] }));
    expect(html).toContain("<span class=\"details-value\">-</span>");
  });

  it("shows sample count", () => {
    const html = buildDetailsOverlayHTML(makeData({ decodeTimes: [1, 2, 3, 4] }));
    expect(html).toContain("4");
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Section: Cache
// ═══════════════════════════════════════════════════════════════════════

describe("Cache section", () => {
  it("shows frame queue length", () => {
    const html = buildDetailsOverlayHTML(makeData({ frameQueueLen: 42 }));
    expect(html).toContain("42");
  });

  it("shows pre-decode queue length with 'ready' label when > 0", () => {
    const html = buildDetailsOverlayHTML(makeData({ nextQueueLen: 256 }));
    expect(html).toContain("256");
    expect(html).toContain("ready");
  });

  it("shows pre-decode queue without 'ready' label when 0", () => {
    const html = buildDetailsOverlayHTML(makeData({ nextQueueLen: 0 }));
    expect(html).toContain("0");
    expect(html).not.toContain("ready");
  });

  it("shows decoded-RGBA residency in MB", () => {
    const html = buildDetailsOverlayHTML(makeData({ decodedQueueBytes: 128 * 1024 * 1024 }));
    expect(html).toContain("128.0 MB");
  });

  it("shows pre-decode job counts", () => {
    const html = buildDetailsOverlayHTML(
      makeData({ bgDecodesLaunched: 3, bgDecodesSkipped: 1497 }),
    );
    expect(html).toContain("3 run");
    expect(html).toContain("1497 deduped");
  });

  it("shows '✓ hit' for frame cache when cacheHit is true", () => {
    const html = buildDetailsOverlayHTML(makeData({ cacheHit: true }));
    expect(html).toContain("✓ hit");
  });

  it("shows 'miss' for frame cache when cacheHit is false", () => {
    const html = buildDetailsOverlayHTML(makeData({ cacheHit: false }));
    expect(html).toContain("miss");
  });

  it("shows '✓' for audio FLAC when hasCachedAudio is true", () => {
    const html = buildDetailsOverlayHTML(makeData({ hasCachedAudio: true }));
    // The Audio FLAC row shows a green checkmark.
    expect(html).toContain("Audio FLAC");
    expect(html).toMatch(/#44aa66.*✓/);
  });

  it("shows '—' for audio FLAC when hasCachedAudio is false", () => {
    const html = buildDetailsOverlayHTML(makeData({ hasCachedAudio: false }));
    // Check specifically that the Audio FLAC row shows em-dash
    expect(html).toMatch(/Audio FLAC[\s\S]*—/);
  });

  it("shows buffer duration in seconds when > 0", () => {
    const html = buildDetailsOverlayHTML(makeData({ cachedAudioDuration: 2.5 }));
    expect(html).toContain("2.5 s");
  });

  it("shows '—' for buffer duration when 0", () => {
    const html = buildDetailsOverlayHTML(makeData({ cachedAudioDuration: 0 }));
    expect(html).toContain("Buf dur.");
    expect(html).not.toContain("0.0 s");
  });

  it("shows audio context state", () => {
    const html = buildDetailsOverlayHTML(makeData({ audioContextState: "suspended" }));
    expect(html).toContain("suspended");
  });

  it("shows '—' for audio context state when null", () => {
    const html = buildDetailsOverlayHTML(makeData({ audioContextState: null }));
    expect(html).toContain("—");
  });

  it("shows 'active' style for audio source when active", () => {
    const html = buildDetailsOverlayHTML(makeData({ audioSourceActive: true }));
    expect(html).toContain("#44aa66"); // green colour for active
    expect(html).toContain("active");
  });

  it("shows 'idle' for audio source when not active", () => {
    // Disable hasCachedAudio too so the Audio FLAC row also doesn't render #44aa66
    const html = buildDetailsOverlayHTML(makeData({ audioSourceActive: false, hasCachedAudio: false, cacheHit: false }));
    expect(html).toContain("idle");
    expect(html).not.toContain("#44aa66");
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Section: Layout (all sections present)
// ═══════════════════════════════════════════════════════════════════════

describe("Layout", () => {
  it("renders all 5 section titles when GOP blocks > 1", () => {
    const html = buildDetailsOverlayHTML(makeData({ totalGopBlocks: 5 }));
    expect(html).toContain("Video");
    expect(html).toContain("Stream");
    expect(html).toContain("GOP");
    expect(html).toContain("Performance");
    expect(html).toContain("Cache");
  });

  it("renders 5 section titles (no GOP + Performance Plot) when totalGopBlocks <= 1", () => {
    const html = buildDetailsOverlayHTML(makeData({ totalGopBlocks: 1 }));
    expect(html).toContain("Video");
    expect(html).toContain("Stream");
    expect(html).toContain("Performance");
    expect(html).toContain("Cache");
    expect(html).toContain("Performance Plot");
    // No GOP section is rendered (only when totalGopBlocks > 1)
    expect(html).not.toContain("class=\"details-section-title\">GOP");
    expect(html.match(/details-section-title/g)!.length).toBe(5);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Audio timeline diagnostics rows (audio-gap attribution — see OPUS.md)
// ═══════════════════════════════════════════════════════════════════════

describe("audioTimelineRows", () => {
  /** A perfectly healthy timeline: nothing late, nothing dropped, rates match. */
  function healthy(
    overrides?: Partial<AudioTimelineDiagnostics>,
  ): AudioTimelineDiagnostics {
    return {
      ctxSampleRate: 48_000,
      bufferSampleRate: 48_000,
      rateMismatch: false,
      epochShiftTotal: 0,
      lastLateBy: 0,
      worstBoundaryResidual: 0,
      scheduled: 12,
      duplicateDrops: 0,
      pastDrops: 0,
      anchorPastEndDrops: 0,
      ...overrides,
    };
  }

  it("renders nothing when there is no diagnostics data", () => {
    expect(audioTimelineRows(undefined)).toBe("");
  });

  it("stays silent on a healthy timeline so the overlay does not grow", () => {
    expect(audioTimelineRows(healthy())).toBe("");
  });

  it("reports a sample-rate mismatch with both rates", () => {
    const html = audioTimelineRows(
      healthy({ ctxSampleRate: 44_100, rateMismatch: true }),
    );
    expect(html).toContain("A/V rate");
    expect(html).toContain("48000 → 44100 Hz");
  });

  it("reports lateness, epoch drift and residual in milliseconds", () => {
    const html = audioTimelineRows(
      healthy({ lastLateBy: 0.042, epochShiftTotal: 0.315, worstBoundaryResidual: 0.0021 }),
    );
    expect(html).toContain("Audio late");
    expect(html).toContain("42 ms");
    expect(html).toContain("Epoch drift");
    expect(html).toContain("315 ms");
    expect(html).toContain("Residual");
    expect(html).toContain("2.1 ms");
  });

  it("breaks dropped GOPs down by reason", () => {
    const html = audioTimelineRows(
      healthy({ duplicateDrops: 3, pastDrops: 1, anchorPastEndDrops: 2 }),
    );
    expect(html).toContain("GOPs dropped");
    expect(html).toContain("3 dup");
    expect(html).toContain("2 anchor");
    // `pastDrops` is the actionable one, so it is highlighted rather than
    // rendered as plain text alongside the others.
    expect(html).toMatch(/>1<\/span> past/);
  });

  it("is embedded in the overlay's Cache section when unhealthy", () => {
    const html = buildDetailsOverlayHTML(
      makeData({ audioTimeline: healthy({ epochShiftTotal: 0.5 }) }),
    );
    expect(html).toContain("Epoch drift");
    expect(html).toContain("500 ms");
  });
});
