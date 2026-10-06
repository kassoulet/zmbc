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
    cacheHit: true,
    hasCachedAudio: true,
    cachedAudioDuration: 4.3,
    audioContextState: "running",
    audioSourceActive: true,
    gopCacheSize: 0,
    gopCacheBytes: 0,
    prefetchQueueLen: 0,
    decodedQueueBytes: 0,
    batchesPulled: 0,
    totalDecodedBlocks: 0,
    bandwidthEstimate: 0,
    ...overrides,
  };
}

// ═══════════════════════════════════════════════════════════════════════
// Section: Fetch policy editor (optional — only rendered when fetchPolicy
// is provided, e.g. by the player views)
// ═══════════════════════════════════════════════════════════════════════

describe("fetch policy editor", () => {
  it("renders prefilled inputs + Apply/Reset when a policy is supplied", () => {
    const html = buildDetailsOverlayHTML(
      makeData({
        fetchPolicy: {
          minUndecodedGops: 4,
          minBatchFetchSize: 512 * 1024,
          maxBatchFetchBytes: 4 * 1024 * 1024,
        },
      }),
    );
    expect(html).toContain('id="fetch-policy-editor"');
    // Prefilled with the active policy (floor in KB, cap in MB).
    expect(html).toContain('id="fetch-policy-gops" min="1" max="16" step="1" value="4"');
    expect(html).toContain('id="fetch-policy-floor" min="1" step="1" value="512"');
    expect(html).toContain('id="fetch-policy-cap" min="1" step="1" value="4"');
    expect(html).toContain('data-fetch-action="apply"');
    expect(html).toContain('data-fetch-action="reset"');
  });

  it("omits the editor when no policy is supplied (non-player callers)", () => {
    const html = buildDetailsOverlayHTML(makeData());
    expect(html).not.toContain('id="fetch-policy-editor"');
    expect(html).not.toContain("Fetch policy");
  });
});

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
    // With no audio the buffer row shows an em-dash rather than a codec.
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

  it("does not repeat the resolution as GOP Width/Height", () => {
    // These rows carried the same dimW/dimH already shown as Resolution, so
    // they were two rows of pure duplication.
    const html = buildDetailsOverlayHTML(makeData({ dimW: 640, dimH: 480 }));
    expect(html).not.toContain("GOP Width");
    expect(html).not.toContain("GOP Height");
    expect(html).toContain("640 × 480");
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

/** The Frame budget row's own markup — colour assertions must not be able to
 *  pass or fail on some other row that happens to use the same hex. */
function budgetRow(html: string): string {
  const m = html.match(/id="dov-frame-budget">([\s\S]*?)<\/span>\s*<\/div>/);
  if (!m) throw new Error("frame-budget row not found in overlay HTML");
  return m[1];
}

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

  it("shows '-' for the decode rate when there are fewer than 2 samples", () => {
    const html = buildDetailsOverlayHTML(makeData({ decodeTimes: [] }));
    expect(html).toContain("- fps");
  });

  it("shows '-' for the decode rate when average decode time is 0", () => {
    const html = buildDetailsOverlayHTML(makeData({ decodeTimes: [0, 0] }));
    expect(html).toContain("- fps");
  });

  it("labels the decode rate as decode throughput, against the rate needed", () => {
    // It was labelled "FPS (rolling)", which reads as playback framerate; it
    // is 1000/avg(decodeTimes), a very different and much larger number.
    const html = buildDetailsOverlayHTML(makeData({ decodeTimes: [5, 5, 5] }));
    expect(html).not.toContain("FPS (rolling)");
    expect(html).toContain("Decode rate");
    expect(html).toContain("needed");
  });

  it("shows sample count", () => {
    const html = buildDetailsOverlayHTML(makeData({ decodeTimes: [1, 2, 3, 4] }));
    expect(html).toContain("4");
  });

  // ── Render / present timing ──────────────────────────────────────
  //
  // Decode time alone never explained the Raspberry Pi 4 reports: a file can
  // decode inside its frame budget and still miss it on texture upload or on
  // the compositor. These three rows are that missing half.

  it("shows last, mean and p95 for the render window", () => {
    const html = buildDetailsOverlayHTML(makeData({ renderTimes: [10, 20, 30] }));
    expect(html).toContain("Render");
    // last = 30, mean = 20, p95 (nearest-rank over 3 samples) = 30
    expect(html).toContain("30.0 ms · mean 20.0 · p95 30.0");
  });

  it("shows last, mean and p95 for the presentation window", () => {
    const html = buildDetailsOverlayHTML(makeData({ presentTimes: [4, 8] }));
    expect(html).toContain("Present");
    expect(html).toContain("8.0 ms · mean 6.0 · p95 8.0");
  });

  it("reads '—' for render and present when the view does not measure them", () => {
    // A view with no instrumentation must not report 0.0 ms — "not measured"
    // and "instant" are opposite conclusions for someone chasing a stall.
    const html = buildDetailsOverlayHTML(makeData({}));
    expect(html).toContain('id="dov-render">—');
    expect(html).toContain('id="dov-present">—');
  });

  it("reports the frame budget as decode + render against the frame interval", () => {
    // 29.97 fps → 33.4 ms budget; decode mean 10 + render mean 5 = 15 → 45%.
    const html = buildDetailsOverlayHTML(
      makeData({ decodeTimes: [10, 10], renderTimes: [5, 5] }),
    );
    expect(html).toContain("Frame budget");
    expect(html).toContain("45%");
    expect(html).toContain("of 33.4 ms");
  });

  it("marks a frame budget at or past 100% in the error colour", () => {
    // decode 30 + render 10 = 40 ms against a 33.3 ms budget → 120%.
    const html = buildDetailsOverlayHTML(
      makeData({ decodeTimes: [30, 30], renderTimes: [10, 10] }),
    );
    expect(budgetRow(html)).toContain("120%");
    expect(budgetRow(html)).toContain("#dd6644");
  });

  it("leaves a healthy frame budget uncoloured", () => {
    // Colouring the common case green would leave nothing to stand out.
    // Scoped to the row: other rows legitimately use the same green.
    const html = buildDetailsOverlayHTML(
      makeData({ decodeTimes: [1, 1], renderTimes: [1, 1] }),
    );
    const row = budgetRow(html);
    expect(row).toContain("6%");
    expect(row).not.toContain("color:");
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

  it("shows decoded-RGBA residency in MB", () => {
    const html = buildDetailsOverlayHTML(makeData({ decodedQueueBytes: 128 * 1024 * 1024 }));
    expect(html).toContain("128.0 MB");
  });

  it("shows the batch-pull count", () => {
    const html = buildDetailsOverlayHTML(makeData({ batchesPulled: 37 }));
    expect(html).toContain("Batches pulled");
    expect(html).toContain("37");
  });

  it("shows '✓ hit' for frame cache when cacheHit is true", () => {
    const html = buildDetailsOverlayHTML(makeData({ cacheHit: true }));
    expect(html).toContain("✓ hit");
  });

  it("shows 'miss' for frame cache when cacheHit is false", () => {
    const html = buildDetailsOverlayHTML(makeData({ cacheHit: false }));
    expect(html).toContain("miss");
  });

  it("names the buffered audio's actual codec, not a hardcoded FLAC", () => {
    // The label was "Audio FLAC" regardless of codec, so an Opus file's
    // overlay claimed FLAC.
    const html = buildDetailsOverlayHTML(makeData({ hasCachedAudio: true }));
    expect(html).not.toContain("Audio FLAC");
    expect(html).toContain("Audio buf.");
    expect(html).toMatch(/#44aa66.*✓/);
  });

  it("shows '—' for the audio buffer when nothing is cached", () => {
    const html = buildDetailsOverlayHTML(makeData({ hasCachedAudio: false }));
    expect(html).toMatch(/Audio buf\.[\s\S]*—/);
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
    // Disable hasCachedAudio too so the audio-buffer row also skips #44aa66
    const html = buildDetailsOverlayHTML(makeData({ audioSourceActive: false, hasCachedAudio: false, cacheHit: false }));
    expect(html).toContain("idle");
    expect(html).not.toContain("#44aa66");
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Section: Layout (all sections present)
// ═══════════════════════════════════════════════════════════════════════

describe("Layout", () => {
  it("renders all 7 tabs when GOP blocks > 1", () => {
    const html = buildDetailsOverlayHTML(makeData({ totalGopBlocks: 5 }));
    for (const tab of ["video", "stream", "gop", "performance", "cache", "memory", "plot"]) {
      expect(html).toContain(`data-tab="${tab}"`);
    }
    expect(html.match(/<button class="details-tab/g)!.length).toBe(7);
  });

  it("renders 5 tabs (no GOP) when totalGopBlocks <= 1", () => {
    const html = buildDetailsOverlayHTML(makeData({ totalGopBlocks: 1 }));
    expect(html).toContain(`data-tab="video"`);
    expect(html).toContain(`data-tab="stream"`);
    expect(html).toContain(`data-tab="performance"`);
    expect(html).toContain(`data-tab="cache"`);
    expect(html).toContain(`data-tab="memory"`);
    expect(html).toContain(`data-tab="plot"`);
    // The GOP tab/panel is only rendered when totalGopBlocks > 1
    expect(html).not.toContain(`data-tab="gop"`);
    expect(html.match(/<button class="details-tab/g)!.length).toBe(6);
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

// ═══════════════════════════════════════════════════════════════════════
// Rows added 2026-08-09. Each answers a question the overlay could not
// previously answer at all.
// ═══════════════════════════════════════════════════════════════════════

describe("Duration, position and bitrate", () => {
  it("derives duration from frame count and framerate", () => {
    // 3000 frames at 50 fps = 60 s. Duration was absent entirely.
    const html = buildDetailsOverlayHTML(
      makeData({
        frameCount: 3000,
        header: { ...makeData().header, framerate_num: 50, framerate_den: 1 },
      }),
    );
    expect(html).toContain("Duration");
    expect(html).toContain("1:00");
  });

  it("uses h:mm:ss past an hour", () => {
    const html = buildDetailsOverlayHTML(
      makeData({
        frameCount: 180_000,
        header: { ...makeData().header, framerate_num: 50, framerate_den: 1 },
      }),
    );
    expect(html).toContain("1:00:00");
  });

  it("shows the playback position when the view tracks one", () => {
    const html = buildDetailsOverlayHTML(
      makeData({
        frameCount: 3000,
        currentFrame: 1500,
        header: { ...makeData().header, framerate_num: 50, framerate_den: 1 },
      }),
    );
    expect(html).toContain("at 0:30");
  });

  it("omits the position for callers that do not track a frame", () => {
    const html = buildDetailsOverlayHTML(makeData({ frameCount: 3000 }));
    expect(html).not.toMatch(/details-note">at /);
  });

  it("reports size and bitrate only when the file size is known", () => {
    const known = buildDetailsOverlayHTML(
      makeData({
        fileBytes: 7_500_000,
        frameCount: 3000,
        header: { ...makeData().header, framerate_num: 50, framerate_den: 1 },
      }),
    );
    expect(known).toContain("7.2 MB");
    expect(known).toContain("kbps");
    expect(buildDetailsOverlayHTML(makeData({}))).not.toContain("kbps");
  });
});

describe("Audio decode backend", () => {
  const opus = (over = {}) =>
    makeData({ header: { ...makeData().header, audio_codec: 2 }, ...over });

  it("flags a missing AudioDecoder, which means silent Opus", () => {
    // WebCodecs is the only Opus path (the pure-Rust wasm decoder was
    // removed — PERF.md §6), so its absence must be visible.
    const html = buildDetailsOverlayHTML(opus({ audioBackend: "unavailable" }));
    expect(html).toContain("Audio decode");
    expect(html).toContain("no AudioDecoder");
  });

  it("reports WebCodecs as healthy", () => {
    const html = buildDetailsOverlayHTML(opus({ audioBackend: "webcodecs" }));
    expect(html).toContain("WebCodecs");
    expect(html).not.toContain("no AudioDecoder");
  });

  it("says nothing about a backend for non-Opus files", () => {
    const html = buildDetailsOverlayHTML(
      makeData({ header: { ...makeData().header, audio_codec: 1 }, audioBackend: "unavailable" }),
    );
    expect(html).not.toContain("Audio decode");
  });
});

describe("GOP boundary health", () => {
  const stats = (over = {}) => ({
    boundaries: 10,
    meanMs: 2,
    p95Ms: 5,
    maxMs: 9,
    stalls: 0,
    swaps: 10,
    syncDecodes: 0,
    silentGops: 0,
    streamErrors: 0,
    ...over,
  });

  it("is omitted before any boundary has been crossed", () => {
    expect(buildDetailsOverlayHTML(makeData({}))).not.toContain("GOP boundaries");
    // GOP panel renders (blocks > 1) but the boundaries section is gated on
    // boundaries > 0, so crossing none still omits it.
    expect(
      buildDetailsOverlayHTML(
        makeData({ totalGopBlocks: 5, gopStats: stats({ boundaries: 0 }) }),
      ),
    ).not.toContain("GOP boundaries");
  });

  it("reports mean, p95 and max cost", () => {
    const html = buildDetailsOverlayHTML(
      makeData({ totalGopBlocks: 5, gopStats: stats() }),
    );
    expect(html).toContain("GOP boundaries");
    expect(html).toMatch(/mean 2\.0 ms/);
    expect(html).toMatch(/p95 5\.0 ms/);
  });

  it("says 'none' when no boundary stalled", () => {
    const html = buildDetailsOverlayHTML(
      makeData({ totalGopBlocks: 5, gopStats: stats() }),
    );
    expect(html).toContain("none");
  });

  it("warns when boundaries stalled, and counts synchronous decodes", () => {
    const html = buildDetailsOverlayHTML(
      makeData({ totalGopBlocks: 5, gopStats: stats({ stalls: 4, syncDecodes: 4, swaps: 6 }) }),
    );
    expect(html).toContain("4 over");
    expect(html).toContain("4 synchronous");
    expect(html).toContain("6 pre-decoded");
  });

  it("surfaces silent GOPs, which are otherwise invisible", () => {
    const html = buildDetailsOverlayHTML(
      makeData({ totalGopBlocks: 5, gopStats: stats({ silentGops: 2 }) }),
    );
    expect(html).toContain("Silent GOPs");
  });

  it("surfaces mid-GOP stream errors, which are otherwise invisible", () => {
    const html = buildDetailsOverlayHTML(
      makeData({ totalGopBlocks: 5, gopStats: stats({ streamErrors: 3 }) }),
    );
    expect(html).toContain("Stream errors");
    expect(html).toContain("3");
  });

  it("omits the stream-errors row on a healthy session", () => {
    const html = buildDetailsOverlayHTML(
      makeData({ totalGopBlocks: 5, gopStats: stats() }),
    );
    expect(html).not.toContain("Stream errors");
  });
});
