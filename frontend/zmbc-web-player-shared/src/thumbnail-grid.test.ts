/**
 * @vitest-environment jsdom
 *
 * Unit tests for the thumbnail-grid module — grid generation,
 * cell mapping, and abort signal handling.
 *
 * Depends on:
 *   - `./decoder` → mocked Decoder with frameCount + decodeFrameAt()
 *   - `./image-format` → canvasToDataURL is auto-mocked to return a fixed
 *     data URL so we don't need actual canvas export in jsdom.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  generateThumbnailGrid,
  getGridCell,
  loadServerThumbgrid,
  type ThumbnailGrid,
} from "./thumbnail-grid";
import type { Decoder, DecodedFrameAt } from "./decoder";

// ── Polyfill HTMLCanvasElement.getContext for jsdom ─────────────────────
// jsdom's canvas stub returns null from getContext('2d'), which breaks
// generateThumbnailGrid at line 103 (ctx.fillStyle = "#000").
// We install a mock CanvasRenderingContext2D on the prototype.
// putImageData records its (data, x, y) args so tests can assert the
// cell-stretch geometry (each cell is a bilinear-resampled 160×120).

const putImageDataCalls: Array<{ data: ImageData; x: number; y: number }> = [];

// jsdom does not define `ImageData` by default; the generator constructs
// one per frame (`new ImageData(clamped, w, h)`). Provide a minimal stand-in
// so the per-frame draw path actually runs in tests (the canvas 2D methods
// are already no-op mocks).
if (typeof ImageData === "undefined") {
  class MockImageData {
    data: Uint8ClampedArray;
    width: number;
    height: number;
    constructor(data: Uint8ClampedArray, sw: number, sh?: number) {
      this.data = data;
      this.width = sw;
      this.height = sh ?? Math.floor(data.length / 4 / sw);
    }
  }
  (globalThis as { ImageData?: unknown }).ImageData = MockImageData;
}

if (typeof HTMLCanvasElement !== "undefined") {
  const origGetContext = HTMLCanvasElement.prototype.getContext;
  HTMLCanvasElement.prototype.getContext = function (type: string, ...args: any[]) {
    if (type === "2d") {
      const mockCtx = {
        _fillStyle: "#000",
        fillStyle: "#000",
        get fillStyle() { return this._fillStyle; },
        set fillStyle(v: string) { this._fillStyle = v; },
        fillRect(_x: number, _y: number, _w: number, _h: number) {
          // no-op — jsdom has no pixel buffer
        },
        putImageData(data: ImageData, x: number, y: number) {
          // Record the call — jsdom has no pixel buffer, but the args
          // (resized cell dims + grid position) are what tests assert.
          putImageDataCalls.push({ data, x, y });
        },
      };
      return mockCtx as unknown as CanvasRenderingContext2D;
    }
    return origGetContext?.call(this, type, ...args) ?? null;
  };
}

// ── Mock canvasToDataURL ──────────────────────────────────────────────

vi.mock("./image-format", () => ({
  canvasToDataURL: vi.fn(() => "data:image/avif;base64,mocked"),
}));

// ── AbortSignal.timeout polyfill (jsdom lacks it) ─────────────────────
if (typeof AbortSignal.timeout !== "function") {
  (AbortSignal as { timeout?: (ms: number) => AbortSignal }).timeout = (ms: number) => {
    const ctrl = new AbortController();
    setTimeout(() => ctrl.abort(), ms);
    return ctrl.signal;
  };
}

// ── Helpers ───────────────────────────────────────────────────────────

/** Build a mock pixel buffer of the given size filled with a known value. */
function makePixels(width: number, height: number, value = 128): Uint8Array {
  const len = width * height * 4; // RGBA
  const buf = new Uint8Array(len);
  buf.fill(value);
  return buf;
}

/** Factory for a mock DecodedFrameAt. */
function makeFrame(
  width: number,
  height: number,
  value = 128,
): DecodedFrameAt {
  return {
    pixels: makePixels(width, height, value),
    width,
    height,
    audio: null,
    audioPcm: false,
    audioSampleRate: 0,
    audioChannels: 0,
    audioStartFrame: 0,
  };
}

/**
 * Create a mock Decoder with the given frame count and optional
 * per-frame pixel dimensions.
 */
function mockDecoder(
  frameCount: number,
  frameW = 320,
  frameH = 240,
  frameValue = 128,
): Decoder {
  return {
    frameCount,
    decodeFrameAt: vi.fn(async (_idx: number) =>
      makeFrame(frameW, frameH, frameValue),
    ),
  } as unknown as Decoder;
}

// ── Pixel builders for the gamma-correct cell-resampling tests ──────────
// These mirror the Rust `resample` tests (`no_aliasing_on_2px_stripes`, …)
// and the cross-language parity fixtures: a 50% black/white mix must
// average to the LINEAR-LIGHT mid-point ≈188, never the gamma-space 128.

/** 2px black / 2px white horizontal stripes (RGBA, alpha 255). */
function makeStripePixels(width: number, height: number): Uint8Array {
  const buf = new Uint8Array(width * height * 4);
  for (let y = 0; y < height; y++) {
    const c = y % 4 < 2 ? 0 : 255;
    for (let x = 0; x < width; x++) buf.set([c, c, c, 255], (y * width + x) * 4);
  }
  return buf;
}

/** 2px black / 2px white checkerboard (RGBA, alpha 255). */
function makeCheckerPixels(width: number, height: number): Uint8Array {
  const buf = new Uint8Array(width * height * 4);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const on = (y % 4 >= 2) !== (x % 4 >= 2);
      const c = on ? 255 : 0;
      buf.set([c, c, c, 255], (y * width + x) * 4);
    }
  }
  return buf;
}

/** Solid RGBA colour. */
function makeSolidPixels(
  width: number,
  height: number,
  c: [number, number, number, number],
): Uint8Array {
  const buf = new Uint8Array(width * height * 4);
  for (let i = 0; i < width * height; i++) buf.set(c, i * 4);
  return buf;
}

/** Mock decoder whose frames are all built by `pixelsFn` (per-frame
 *  identical, so a 1-frame grid is enough to inspect a resampled cell). */
function mockDecoderWithPixels(
  frameCount: number,
  frameW: number,
  frameH: number,
  pixelsFn: (w: number, h: number) => Uint8Array,
): Decoder {
  return {
    frameCount,
    decodeFrameAt: vi.fn(async () => ({
      pixels: pixelsFn(frameW, frameH),
      width: frameW,
      height: frameH,
      audio: null,
      audioPcm: false,
      audioSampleRate: 0,
      audioChannels: 0,
      audioStartFrame: 0,
    })),
  } as unknown as Decoder;
}

// ═══════════════════════════════════════════════════════════════════════
// getGridCell
// ═══════════════════════════════════════════════════════════════════════

describe("getGridCell", () => {
  /** A grid with 10 thumbnails (2 rows × 5 cols) for a 100-frame video. */
  const grid: ThumbnailGrid = {
    dataUrl: "data:image/avif;base64,demo",
    cols: 5,
    rows: 2,
    cellW: 160,
    cellH: 120,
    thumbCount: 10,
    frameCount: 100,
    frameIndices: [0, 10, 20, 30, 40, 50, 60, 70, 80, 90],
  };

  it("returns null for a grid with zero thumbnails", () => {
    const empty: ThumbnailGrid = {
      ...grid,
      thumbCount: 0,
      frameIndices: [],
    };
    expect(getGridCell(empty, 0)).toBeNull();
  });

  it("returns position for the first thumbnail (frame 0 → col 0, row 0)", () => {
    const cell = getGridCell(grid, 0);
    expect(cell).not.toBeNull();
    expect(cell!.col).toBe(0);
    expect(cell!.row).toBe(0);
    expect(cell!.x).toBe(0);
    expect(cell!.y).toBe(0);
  });

  it("returns position for the second thumbnail (frame 10 → col 1, row 0)", () => {
    const cell = getGridCell(grid, 10);
    expect(cell).not.toBeNull();
    expect(cell!.col).toBe(1);
    expect(cell!.row).toBe(0);
    expect(cell!.x).toBe(160);
    expect(cell!.y).toBe(0);
  });

  it("returns position for a frame exactly matching a thumbnail index", () => {
    const cell = getGridCell(grid, 50);
    expect(cell).not.toBeNull();
    expect(cell!.col).toBe(0); // col = 5 % 5 = 0
    expect(cell!.row).toBe(1); // row = floor(5 / 5) = 1
    expect(cell!.x).toBe(0);
    expect(cell!.y).toBe(120);
  });

  it("returns the nearest thumbnail for a frame between two thumbnails", () => {
    // Frame 44 is closer to 40 (dist 4) than to 50 (dist 6).
    const cell = getGridCell(grid, 44);
    expect(cell).not.toBeNull();
    expect(cell!.col).toBe(4); // index of 40 in frameIndices = 4
    expect(cell!.x).toBe(4 * 160); // col 4 → x = 640
  });

  it("maps the last frame to the last thumbnail", () => {
    // frameIndices = [0,10,20,30,40,50,60,70,80,90]
    // Frame 100 is closest to index 9 (frame 90, dist 10).
    // index 9: col = 9 % 5 = 4, row = floor(9 / 5) = 1
    const cell = getGridCell(grid, 100);
    expect(cell).not.toBeNull();
    expect(cell!.col).toBe(4);
    expect(cell!.row).toBe(1);
    expect(cell!.x).toBe(640); // 4 × 160
    expect(cell!.y).toBe(120); // 1 × 120
  });

  it("maps a frame near the end to the nearest thumbnail (never null for a non-empty grid)", () => {
    const sparse: ThumbnailGrid = {
      ...grid,
      frameIndices: [0, 50, 99],
      thumbCount: 3,
      rows: 1,
    };
    // Closest to frame 100 is index 2 (frame 99, dist 1).
    const cell = getGridCell(sparse, 100);
    expect(cell).not.toBeNull();
    expect(cell!.col).toBe(2); // index 2 → col 2
  });
});

// ═══════════════════════════════════════════════════════════════════════
// generateThumbnailGrid
// ═══════════════════════════════════════════════════════════════════════

describe("generateThumbnailGrid", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("returns null for a decoder with 0 frames", async () => {
    const dec = mockDecoder(0);
    const result = await generateThumbnailGrid(dec);
    expect(result).toBeNull();
    expect(dec.decodeFrameAt).not.toHaveBeenCalled();
  });

  it("generates a single thumbnail for a 1-frame video", async () => {
    const dec = mockDecoder(1);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    expect(result!.thumbCount).toBe(1);
    expect(result!.frameIndices).toEqual([0]);
    expect(result!.cols).toBe(8);
    expect(result!.rows).toBe(1);
    expect(result!.cellW).toBe(160);
    expect(result!.cellH).toBe(120);
    expect(result!.frameCount).toBe(1);
    expect(dec.decodeFrameAt).toHaveBeenCalledTimes(1);
    expect(dec.decodeFrameAt).toHaveBeenCalledWith(0);
  });

  it("generates thumbnails for all frames when frameCount <= MAX_THUMBS", async () => {
    const dec = mockDecoder(10);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    // Each frame becomes a thumbnail since 10 <= 50.
    expect(result!.thumbCount).toBe(10);
    expect(result!.frameIndices).toEqual([0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    expect(result!.rows).toBe(2); // ceil(10 / 5) = 2
  });

  it("generates at most MAX_THUMBS + 1 thumbnails for large videos (last-frame guarantee)", async () => {
    const dec = mockDecoder(1000);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    // MAX_THUMBS = 50, but the "always include last frame" logic can add
    // one extra if the last computed index isn't already the final frame.
    expect(result!.thumbCount).toBeLessThanOrEqual(51);
    // Should include the first and last frames.
    expect(result!.frameIndices[0]).toBe(0);
    expect(result!.frameIndices[result!.frameIndices.length - 1]).toBe(999);
  });

  it("always includes the last frame", async () => {
    const dec = mockDecoder(200);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    expect(result!.frameIndices[result!.frameIndices.length - 1]).toBe(199);
  });

  it("avoids duplicate frame indices at the end", async () => {
    // 46 frames → step = 1, indices 0..45, last = 45
    const dec = mockDecoder(46);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    // All 46 frames should be unique.
    const unique = new Set(result!.frameIndices);
    expect(unique.size).toBe(result!.frameIndices.length);
  });

  it("computes correct grid dimensions", async () => {
    // 17 thumbnails → 3 rows (ceil(17/8) = 3), grid = 1280 × 360
    const dec = mockDecoder(17);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    expect(result!.cols).toBe(8);
    expect(result!.rows).toBe(3); // ceil(17 / 8)
    expect(result!.cellW).toBe(160);
    expect(result!.cellH).toBe(120);
  });

  it("returns a non-empty dataUrl", async () => {
    const dec = mockDecoder(5);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    expect(typeof result!.dataUrl).toBe("string");
    expect(result!.dataUrl.length).toBeGreaterThan(0);
  });

  it("handles non-square aspect ratios — oversized width", async () => {
    // 640×240 video → thumbnail cell filled centred.
    const dec = mockDecoder(3, 640, 240);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    expect(result!.thumbCount).toBe(3);
    // decodeFrameAt should have been called 3 times.
    expect(dec.decodeFrameAt).toHaveBeenCalledTimes(3);
  });

  it("handles non-square aspect ratios — oversized height", async () => {
    // 160×480 video → thumbnail cell filled centred.
    const dec = mockDecoder(3, 160, 480);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    expect(result!.thumbCount).toBe(3);
  });

  it("resamples every frame to a full-bleed 160×120 cell", async () => {
    putImageDataCalls.length = 0;
    // Non-4:3 source (640×240): the old contain-fit would letterbox it
    // (drawW=160, drawH=60, oy=30 → dy not a multiple of 120).
    const dec = mockDecoder(3, 640, 240);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    expect(putImageDataCalls.length).toBe(3);
    for (const { data, x, y } of putImageDataCalls) {
      // Full-bleed 4:3 cell (bilinear-resampled), no letterbox offsets.
      expect(data.width).toBe(160);
      expect(data.height).toBe(120);
      // Each cell starts at a grid position — not shifted by ox/oy.
      expect(x % 160).toBe(0);
      expect(y % 120).toBe(0);
    }
  });

  // ── Gamma-correct (linear-light) cell resampling ──────────────────────
  // The bilinear kernel blends in linear light (IEC 61966-2-1): a 50%
  // black/white mix must average to ≈188, never the gamma-space 128.
  // These pin that behavior through the REAL generator path (decode →
  // cell-stretch resample → putImageData), not a direct kernel call.

  it("resamples a 50% stripe mix to the linear-light mid-point ≈188", async () => {
    putImageDataCalls.length = 0;
    // 640×480 → 160×120 is the 4:1 case where the taps straddle the 2px
    // stripe boundaries (exactly the Rust `no_aliasing_on_2px_stripes`
    // fixture); at 320×240 the 2:1 taps land in-phase on the stripes and
    // sample pure black/white instead. The 4:1 case is what server
    // grids see (640×480 captures → 160×120 cells).
    const dec = mockDecoderWithPixels(1, 640, 480, makeStripePixels);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    expect(putImageDataCalls.length).toBe(1);
    const cell = putImageDataCalls[0].data.data; // 160×120 RGBA
    const vals: number[] = [];
    for (let i = 0; i < cell.length; i += 4) vals.push(cell[i]);
    const mean = vals.reduce((a, b) => a + b, 0) / vals.length;
    // Linear-light average of black/white ≈ 188 (gamma-space would be 128).
    expect(mean).toBeGreaterThan(175);
    expect(mean).toBeLessThan(200);
    // Every output pixel is the (near-)uniform blend, not a 0/255 pick.
    const max = Math.max(...vals);
    const min = Math.min(...vals);
    expect(max - min).toBeLessThan(8);
  });

  it("resamples a 50% checkerboard mix to ≈188 (dithering case)", async () => {
    putImageDataCalls.length = 0;
    const dec = mockDecoderWithPixels(1, 640, 480, makeCheckerPixels);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    const cell = putImageDataCalls[0].data.data;
    const vals: number[] = [];
    for (let i = 0; i < cell.length; i += 4) vals.push(cell[i]);
    const mean = vals.reduce((a, b) => a + b, 0) / vals.length;
    expect(mean).toBeGreaterThan(175);
    expect(mean).toBeLessThan(200);
    const max = Math.max(...vals);
    const min = Math.min(...vals);
    expect(max - min).toBeLessThan(8);
  });

  it("keeps solid colours byte-exact through the generator (sRGB round-trip)", async () => {
    putImageDataCalls.length = 0;
    const dec = mockDecoderWithPixels(
      1,
      640,
      480,
      (w, h) => makeSolidPixels(w, h, [200, 90, 30, 255]),
    );
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    const cell = putImageDataCalls[0].data.data;
    // Solid fills survive the transfer round-trip exactly.
    expect(cell[0]).toBe(200);
    expect(cell[1]).toBe(90);
    expect(cell[2]).toBe(30);
    expect(cell[3]).toBe(255); // alpha untouched (never transfer-mapped)
  });

  it("alpha is blended linearly (never transfer-mapped) — 50% mix → ~127", async () => {
    putImageDataCalls.length = 0;
    // Half the stripes are fully transparent black; the rest opaque white.
    const pixelsFn = (w: number, h: number) => {
      const buf = new Uint8Array(w * h * 4);
      for (let y = 0; y < h; y++) {
        const opaque = y % 4 >= 2;
        for (let x = 0; x < w; x++) {
          const i = (y * w + x) * 4;
          buf.set([0, 0, 0, opaque ? 255 : 0], i);
        }
      }
      return buf;
    };
    const dec = mockDecoderWithPixels(1, 640, 480, pixelsFn);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    const cell = putImageDataCalls[0].data.data;
    for (let i = 3; i < cell.length; i += 4) {
      // Alpha is blended linearly: 50% of 255 → ~128 (average of 255/0).
      expect(cell[i]).toBeGreaterThan(120);
      expect(cell[i]).toBeLessThan(135);
    }
  });

  it("skips frames that fail to decode", async () => {
    const dec = mockDecoder(5);
    // Make decodeFrameAt reject on the third call.
    (dec.decodeFrameAt as ReturnType<typeof vi.fn>)
      .mockResolvedValueOnce(makeFrame(320, 240))
      .mockResolvedValueOnce(makeFrame(320, 240))
      .mockRejectedValueOnce(new Error("decode failed"))
      .mockResolvedValueOnce(makeFrame(320, 240))
      .mockResolvedValueOnce(makeFrame(320, 240));
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    // decodeFrameAt was called 5 times but the failed frame was skipped.
    // The grid still contains 5 thumbnails (frameIndices still has 5 entries).
    expect(result!.thumbCount).toBe(5);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// AbortSignal
// ═══════════════════════════════════════════════════════════════════════

describe("abort signal", () => {
  it("returns null when signal is already aborted before generation starts", async () => {
    const dec = mockDecoder(10);
    const ctrl = new AbortController();
    ctrl.abort();
    const result = await generateThumbnailGrid(dec, ctrl.signal);
    expect(result).toBeNull();
    expect(dec.decodeFrameAt).not.toHaveBeenCalled();
  });

  it("returns null when aborted mid-generation", async () => {
    const dec = mockDecoder(100);
    const ctrl = new AbortController();

    // Make the third decodeFrameAt call slow, then abort during it.
    let resolveSlow!: (v: DecodedFrameAt) => void;
    const slowPromise = new Promise<DecodedFrameAt>((r) => {
      resolveSlow = r;
    });

    (dec.decodeFrameAt as ReturnType<typeof vi.fn>)
      .mockResolvedValueOnce(makeFrame(320, 240))
      .mockResolvedValueOnce(makeFrame(320, 240))
      .mockReturnValueOnce(slowPromise)
      .mockResolvedValue(makeFrame(320, 240));

    // Start generation and abort before the slow frame resolves.
    const genPromise = generateThumbnailGrid(dec, ctrl.signal);
    ctrl.abort();
    resolveSlow(makeFrame(320, 240)); // Resolve anyway (should be ignored).

    const result = await genPromise;
    expect(result).toBeNull();
  });
});

// ═══════════════════════════════════════════════════════════════════════
// loadServerThumbgrid
// ═══════════════════════════════════════════════════════════════════════

describe("loadServerThumbgrid", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  /** Stub global fetch: HEAD probe → 200 (or 404). Any other method/URL
   *  (e.g. a .layout.json fetch) would surface as a test failure. */
  function stubGridPresent(ok = true) {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (_url: string, init?: RequestInit) => {
        if (init?.method === "HEAD") {
          return new Response(null, { status: ok ? 200 : 404 });
        }
        return new Response(null, { status: 405 });
      }),
    );
  }

  it("skips the HEAD probe with probe: false (browse cards, )", async () => {
    stubGridPresent();
    const grid = await loadServerThumbgrid("https://x.example/np-thumbgrid.avif", {
      gopCount: 3,
      probe: false,
    });
    expect(grid?.thumbCount).toBe(3);
    expect(vi.mocked(globalThis.fetch)).not.toHaveBeenCalled();
  });

  it("builds a fixed 8-col grid from gopCount (no layout.json fetch)", async () => {
    stubGridPresent();
    const grid = await loadServerThumbgrid("https://x.example/v-thumbgrid.avif", {
      gopCount: 3,
      frameCount: 250,
    });
    expect(grid).not.toBeNull();
    expect(grid!.dataUrl).toBe("https://x.example/v-thumbgrid.avif");
    expect(grid!.cols).toBe(8);
    expect(grid!.rows).toBe(1); // ceil(3/8)
    expect(grid!.cellW).toBe(160);
    expect(grid!.cellH).toBe(120);
    expect(grid!.thumbCount).toBe(3);
    expect(grid!.frameCount).toBe(250);
    // 250 frames distributed evenly across 3 GOPs: 84, 83, 83.
    expect(grid!.frameCounts).toEqual([84, 83, 83]);
    expect(grid!.frameIndices).toEqual([0, 84, 167]);
    // Only the HEAD probe fires — never a .layout.json sidecar.
    const fetchMock = vi.mocked(globalThis.fetch);
    expect(fetchMock).toHaveBeenCalledWith(
      "https://x.example/v-thumbgrid.avif",
      expect.objectContaining({ method: "HEAD" }),
    );
    for (const [url] of vi.mocked(fetchMock).mock.calls) {
      expect(String(url)).not.toContain(".layout.json");
    }
  });

  it("uses the caller's per-GOP frame counts when provided", async () => {
    stubGridPresent();
    const grid = await loadServerThumbgrid("https://x.example/v-thumbgrid.avif", {
      gopCount: 3,
      frameCount: 250,
      gopFrameCounts: [100, 100, 50],
    });
    expect(grid).not.toBeNull();
    expect(grid!.frameCounts).toEqual([100, 100, 50]);
    expect(grid!.frameIndices).toEqual([0, 100, 200]);
    expect(grid!.frameCount).toBe(250);
  });

  it("computes multiple rows for more than 8 GOPs", async () => {
    stubGridPresent();
    const grid = await loadServerThumbgrid("https://x.example/v-thumbgrid.avif", {
      gopCount: 17,
      frameCount: 340,
    });
    expect(grid).not.toBeNull();
    expect(grid!.cols).toBe(8);
    expect(grid!.rows).toBe(3); // ceil(17/8)
  });

  it("caps the sheet at 64 cells — 100 GOPs sample every 2nd (stride 2)", async () => {
    stubGridPresent();
    const grid = await loadServerThumbgrid("https://x.example/v-thumbgrid.avif", {
      gopCount: 100,
      frameCount: 500,
    });
    expect(grid).not.toBeNull();
    expect(grid!.gopStride).toBe(2);
    expect(grid!.thumbCount).toBe(50); // ceil(100/2)
    expect(grid!.rows).toBe(7); // ceil(50/8)
    expect(grid!.cols).toBe(8);
    // Per-GOP even distribution (5 frames each) aggregates into buckets of
    // 2 GOPs → 10 frames per cell.
    expect(grid!.frameCounts).toHaveLength(50);
    expect(grid!.frameCounts![0]).toBe(10);
    expect(grid!.frameCounts![49]).toBe(10);
    expect(grid!.frameCount).toBe(500);
    expect(grid!.frameIndices[0]).toBe(0);
    expect(grid!.frameIndices[1]).toBe(10);
    expect(grid!.frameIndices[49]).toBe(490);
  });

  it("caps at 64 cells exactly for 128 GOPs (stride 2)", async () => {
    stubGridPresent();
    const grid = await loadServerThumbgrid("https://x.example/v-thumbgrid.avif", {
      gopCount: 128,
      frameCount: 256,
    });
    expect(grid).not.toBeNull();
    expect(grid!.gopStride).toBe(2);
    expect(grid!.thumbCount).toBe(64);
    expect(grid!.rows).toBe(8);
  });

  it("uses stride 3 beyond 128 GOPs so the sheet never exceeds 64 cells", async () => {
    stubGridPresent();
    const grid = await loadServerThumbgrid("https://x.example/v-thumbgrid.avif", {
      gopCount: 129,
      frameCount: 258,
    });
    expect(grid).not.toBeNull();
    expect(grid!.gopStride).toBe(3);
    expect(grid!.thumbCount).toBe(43); // ceil(129/3)
  });

  it("aggregates caller per-GOP counts into stride buckets", async () => {
    stubGridPresent();
    // 100 GOPs of 1 frame each → stride 2 → 50 cells of 2 frames.
    const grid = await loadServerThumbgrid("https://x.example/v-thumbgrid.avif", {
      gopCount: 100,
      frameCount: 100,
      gopFrameCounts: Array.from({ length: 100 }, () => 1),
    });
    expect(grid).not.toBeNull();
    expect(grid!.gopStride).toBe(2);
    expect(grid!.thumbCount).toBe(50);
    expect(grid!.frameCounts).toHaveLength(50);
    expect(grid!.frameCounts!.every((c) => c === 2)).toBe(true);
    expect(grid!.frameIndices[0]).toBe(0);
    expect(grid!.frameIndices[49]).toBe(98);
  });

  it("nearest-thumbnail fallback samples GOP indices by stride", async () => {
    stubGridPresent();
    const grid = await loadServerThumbgrid("https://x.example/v-thumbgrid.avif", {
      gopCount: 100,
    });
    expect(grid).not.toBeNull();
    expect(grid!.gopStride).toBe(2);
    expect(grid!.thumbCount).toBe(50);
    expect(grid!.frameCounts).toBeUndefined();
    expect(grid!.frameIndices[0]).toBe(0);
    expect(grid!.frameIndices[1]).toBe(2);
    expect(grid!.frameIndices[49]).toBe(98);
  });

  it("keeps stride 1 (no cap) for 64 GOPs or fewer", async () => {
    stubGridPresent();
    const grid = await loadServerThumbgrid("https://x.example/v-thumbgrid.avif", {
      gopCount: 64,
      frameCount: 128,
    });
    expect(grid).not.toBeNull();
    expect(grid!.gopStride).toBe(1);
    expect(grid!.thumbCount).toBe(64);
    expect(grid!.rows).toBe(8);
  });

  it("falls back to nearest-thumbnail mapping when totals are unknown", async () => {
    stubGridPresent();
    const grid = await loadServerThumbgrid("https://x.example/v-thumbgrid.avif", {
      gopCount: 3,
    });
    expect(grid).not.toBeNull();
    expect(grid!.thumbCount).toBe(3);
    expect(grid!.frameCounts).toBeUndefined();
    expect(grid!.frameIndices).toEqual([0, 1, 2]);
  });

  it("returns null when the grid file is missing (404 HEAD)", async () => {
    stubGridPresent(false);
    const grid = await loadServerThumbgrid("https://x.example/v-thumbgrid.avif", {
      gopCount: 3,
    });
    expect(grid).toBeNull();
  });

  it("returns null without a gopCount", async () => {
    stubGridPresent();
    const grid = await loadServerThumbgrid("https://x.example/v-thumbgrid.avif");
    expect(grid).toBeNull();
  });

  it("returns null when the HEAD fetch rejects (network failure)", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => { throw new Error("network"); }));
    const grid = await loadServerThumbgrid("https://x.example/v-thumbgrid.avif", {
      gopCount: 3,
    });
    expect(grid).toBeNull();
  });
});

// ═══════════════════════════════════════════════════════════════════════
// getGridCell with server-grid frameCounts (containing-cell mapping)
// ═══════════════════════════════════════════════════════════════════════

describe("getGridCell with frameCounts (server grids)", () => {
  const grid: ThumbnailGrid = {
    dataUrl: "https://x.example/v-thumbgrid.avif",
    cols: 3,
    rows: 1,
    cellW: 160,
    cellH: 120,
    thumbCount: 3,
    frameCount: 250,
    frameIndices: [0, 100, 200],
    frameCounts: [100, 100, 50],
  };

  it("maps a frame to its containing cell (not the nearest boundary)", () => {
    // Frame 199 belongs to cell 1 ([100,200)) — the nearest-start heuristic
    // would pick cell 2 (200, dist 1). Containing-cell must pick cell 1.
    const cell = getGridCell(grid, 199);
    expect(cell).not.toBeNull();
    expect(cell!.col).toBe(1);
    expect(cell!.x).toBe(160);
  });

  it("maps the first frame of a cell to that cell", () => {
    const cell = getGridCell(grid, 100);
    expect(cell!.col).toBe(1);
  });

  it("clamps frames past the last GOP to the last cell", () => {
    const cell = getGridCell(grid, 5000);
    expect(cell).not.toBeNull();
    expect(cell!.col).toBe(2);
  });

  it("maps every frame to cell 0 for a degenerate all-zero layout", () => {
    const degenerate: ThumbnailGrid = {
      ...grid,
      frameCounts: [0, 0, 0],
      frameCount: 0,
    };
    expect(getGridCell(degenerate, 42)!.col).toBe(0);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Edge cases
// ═══════════════════════════════════════════════════════════════════════

describe("edge cases", () => {
  it("handles extremely wide frame (e.g. 800×100)", async () => {
    const dec = mockDecoder(3, 800, 100);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    expect(result!.thumbCount).toBe(3);
  });

  it("handles extremely tall frame (e.g. 100×800)", async () => {
    const dec = mockDecoder(3, 100, 800);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    expect(result!.thumbCount).toBe(3);
  });

  it("handles 1×1 pixel video", async () => {
    const dec = mockDecoder(3, 1, 1);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    expect(result!.thumbCount).toBe(3);
  });

  it("returns null when canvasToDataURL throws", async () => {
    const { canvasToDataURL } = await import("./image-format");
    const mock = vi.mocked(canvasToDataURL);
    mock.mockImplementation(() => { throw new Error("export failed"); });
    const dec = mockDecoder(3);
    const result = await generateThumbnailGrid(dec);
    expect(result).toBeNull();
    // Reset the mock to prevent contamination of subsequent tests.
    mock.mockReset();
    mock.mockImplementation(() => "data:image/avif;base64,mocked");
  });

  it("right number of rows for fractional thumbnails", async () => {
    // 12 thumbnails → ceil(12 / 8) = 2 rows, grid = 1280 × 240
    const dec = mockDecoder(12);
    const result = await generateThumbnailGrid(dec);
    expect(result).not.toBeNull();
    expect(result!.rows).toBe(2);
  });
});
