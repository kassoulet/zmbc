/**
 * Unit tests for the browse view — manifest entry rendering, formatting,
 * XSS safety, and DOM structure.
 *
 * Uses jsdom for DOM manipulation.  The WASM-dependent `Decoder`, router,
 * and manifest loader are mocked.
 *
 * Local IndexedDB card rendering and blob URL lifecycle are tested
 * separately (storage.test.ts) and via browser-use E2E.
 *
 * @vitest-environment jsdom
 */

import { describe, it, expect, beforeEach, afterEach, vi, test } from "vitest";
import "fake-indexeddb/auto";

// ═══════════════════════════════════════════════════════════════════
// NOTE: Local IndexedDB card rendering, importFiles, and blob URL
// lifecycle (track/untrack/revoke) require browser-level E2E testing
// because Node's URL.createObjectURL rejects fake-indexeddb Blobs.
// Those scenarios are listed as test.todo below so the gap is
// visible in test reports.  storage.test.ts covers the IndexedDB
// layer independently.
// ═══════════════════════════════════════════════════════════════════

// ── Hoisted mocks ──────────────────────────────────────────────────

const { navigate, loadManifest } = vi.hoisted(() => ({
  navigate: vi.fn(),
  loadManifest: vi.fn(),
}));

vi.mock("../src/router", () => ({ navigate }));
vi.mock("../src/manifest", () => ({ loadManifest }));

// listVideos uses fake-indexeddb which relies on macrotasks (setTimeout).
// Mock it to resolve instantly as a microtask, consistent with loadManifest.
vi.mock("../src/storage", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/storage")>();
  return {
    ...actual,
    listVideos: vi.fn().mockResolvedValue([]),
  };
});

const { MockDecoder, resetDecoderProto } = vi.hoisted(() => {
  class _MockDecoder {
    frameCount = 0;
    _header: any = null;
    streaming = false;
    lastUrl = "";

    async loadStreaming(url: string) {
      this.lastUrl = url;
      this.streaming = true;
      return this._header ?? {
        width: 4, height: 4, framerate_num: 60, framerate_den: 1,
        pixel_format: 0x20, compression: 1, audio_codec: 0,
      };
    }
    getHeader() {
      return this._header ?? {
        width: 4, height: 4, framerate_num: 60, framerate_den: 1,
        pixel_format: 0x20, compression: 1, audio_codec: 0,
      };
    }
    get metadata_json() { return null; }
    async decodeFrame(_i: number) { return new Uint8Array(16); }
  }

  const _origLS = _MockDecoder.prototype.loadStreaming;
  const _origGH = _MockDecoder.prototype.getHeader;
  const _origDF = _MockDecoder.prototype.decodeFrame;

  return {
    MockDecoder: _MockDecoder,
    resetDecoderProto() {
      _MockDecoder.prototype.loadStreaming = _origLS;
      _MockDecoder.prototype.getHeader = _origGH;
      _MockDecoder.prototype.decodeFrame = _origDF;
      delete (_MockDecoder.prototype as any)._header;
      delete (_MockDecoder.prototype as any).frameCount;
    },
  };
});

vi.mock("zmbc-web-player-shared/decoder", () => ({
  Decoder: MockDecoder,
  ZmbcMetadata: {} as any,
  HeaderInfo: {} as any,
}));

// ── Imports ────────────────────────────────────────────────────────

import { renderBrowse } from "../src/browse";

// ── Helpers ────────────────────────────────────────────────────────

async function flush(n = 2) {
  for (let i = 0; i < n; i++) await Promise.resolve();
}

function makeContainer(): HTMLElement {
  const el = document.createElement("div");
  document.body.appendChild(el);
  return el;
}

// ── Setup / teardown ───────────────────────────────────────────────

beforeEach(() => {
  resetDecoderProto();
  navigate.mockReset();
  loadManifest.mockReset();
});

afterEach(() => {
  document.body.innerHTML = "";
});

// ═══════════════════════════════════════════════════════════════════
describe("renderBrowse DOM structure", () => {
  it("renders heading, nav links, import zone, grid", () => {
    loadManifest.mockResolvedValue({ version: 1, entries: [] });
    const c = makeContainer();
    renderBrowse(c);
    expect(c.querySelector("h1")?.textContent).toContain("ZMBC");
    expect(c.querySelector("h1")?.textContent).toContain(".stream");
    expect(c.querySelector(".browse-nav")?.textContent).toContain("Player");
    expect(c.querySelector(".browse-nav")?.textContent).toContain("Encode");
    expect(c.querySelector("#browse-import")).not.toBeNull();
    expect(c.querySelector("#browse-drop")).not.toBeNull();
    expect(c.querySelector("#grid")).not.toBeNull();
  });

  it("stashes __browseCleanup on container", () => {
    loadManifest.mockResolvedValue({ version: 1, entries: [] });
    const c = makeContainer();
    renderBrowse(c);
    expect(typeof (c as any).__browseCleanup).toBe("function");
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("empty state", () => {
  it("shows empty message when manifest is empty", async () => {
    loadManifest.mockResolvedValue({ version: 1, entries: [] });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    expect(c.querySelector("#grid")!.textContent).toContain("Your collection is empty");
    expect(c.querySelector(".card")).toBeNull();
  });

  it("falls back to empty state when loadManifest rejects", async () => {
    loadManifest.mockRejectedValue(new Error("Network error"));
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    expect(c.querySelector("#grid")!.querySelector(".empty")).not.toBeNull();
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("card rendering — manifest entries", () => {
  it("renders title, description, tags, meta badge", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{
        url: "https://example.com/d.zmbc",
        title: "Demo", description: "A test", tags: ["dos", "pal8"],
        width: 640, height: 480, frameCount: 500,
        framerateNum: 60, framerateDen: 1, pixelFormat: 0x08,
      }],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const card = c.querySelector(".card")!;
    expect(card.querySelector(".card-title")?.textContent).toBe("Demo");
    expect(card.querySelector(".card-desc")?.textContent).toBe("A test");
    expect(card.querySelector(".card-meta")?.textContent).toContain("640×480");
    expect(card.querySelector(".card-meta")?.textContent).toContain("pal8");
    expect(card.querySelectorAll(".tag")).toHaveLength(2);
  });

  it("renders multiple cards", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "A" },
        { url: "b.zmbc", title: "B" },
        { url: "c.zmbc", title: "C" },
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    expect(c.querySelectorAll(".card")).toHaveLength(3);
  });

  it("card click triggers navigate with correct URL", async () => {
    const url = "https://example.com/foo.zmbc";
    loadManifest.mockResolvedValue({ version: 1, entries: [{ url, title: "X" }] });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    (c.querySelector(".card") as HTMLElement).click();
    expect(navigate).toHaveBeenCalledWith(`/watch?url=${encodeURIComponent(url)}`);
  });

  it("thumbnail <img> when provided, placeholder div otherwise", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "A", thumbnail: "https://x.com/t.png" },
        { url: "b.zmbc", title: "B" },
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const cards = c.querySelectorAll(".card");
    expect(cards[0].querySelector(".card-thumb")!.tagName).toBe("IMG");
    expect(cards[1].querySelector(".card-thumb")!.classList.contains("placeholder")).toBe(true);
  });

  it("applies manifest title/description to header", async () => {
    loadManifest.mockResolvedValue({
      version: 1, entries: [],
      title: "My Archive", description: "Best captures",
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    expect(c.querySelector("h1")?.textContent).toBe("My Archive");
    expect(c.querySelector(".tagline")?.textContent).toBe("Best captures");
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("formatMeta via card rendering", () => {
  it("formats resolution, duration, pixel format", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{
        url: "x.zmbc", title: "M", width: 800, height: 600,
        frameCount: 120, framerateNum: 60, framerateDen: 1, pixelFormat: 0x10,
      }],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const meta = c.querySelector(".card-meta")?.textContent ?? "";
    expect(meta).toContain("800×600");
    expect(meta).toContain("0:02");
    expect(meta).toContain("60.00 fps");
    expect(meta).toContain("rgb565");
  });

  it("omits pixel format when 0", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{ url: "x.zmbc", title: "N", pixelFormat: 0 }],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    expect(c.querySelector(".card-meta")?.textContent).toBe("");
  });

  it("shows hex for unknown pixel format", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{ url: "x.zmbc", title: "U", pixelFormat: 0x42 }],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    expect(c.querySelector(".card-meta")?.textContent).toContain("0x42");
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("TODO: local card + import + blob URL lifecycle", () => {
  test.todo("local card rendering from IndexedDB entries");
  test.todo("importFiles — drag-drop .zmbc files adds cards and IndexedDB entries");
  test.todo("importFiles — skips non-.zmbc files");
  test.todo("importFiles — continues past metadata extraction failure");
  test.todo("importFiles — continues past addVideo failure (error isolation)");
  test.todo("local card delete removes from DOM and IndexedDB");
  test.todo("empty state shown after deleting last local card");
  test.todo("blob URL lifecycle — trackBlobUrl on local card render");
  test.todo("blob URL lifecycle — untrackBlobUrl + revoke on delete");
  test.todo("blob URL lifecycle — __browseCleanup revokes all tracked URLs");
  test.todo("card-error class when getVideoUrl returns undefined");
  test.todo("merges manifest + local entries with correct ordering");
});

// ═══════════════════════════════════════════════════════════════════
describe("XSS safety", () => {
  it("escapes HTML in titles, descriptions, tags", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{
        url: "x.zmbc",
        title: '<script>alert(1)</script>',
        description: "<b>bold</b>",
        tags: ['<img onerror=alert(1)>'],
      }],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const html = c.innerHTML;
    expect(html).not.toContain("<script>alert");
    expect(html).not.toContain("<b>bold</b>");
    expect(html).not.toContain("<img onerror");
    expect(html).toContain("&lt;script&gt;");
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("__browseCleanup", () => {
  it("is callable and idempotent across renderBrowse calls", () => {
    loadManifest.mockResolvedValue({ version: 1, entries: [] });
    const c = makeContainer();

    renderBrowse(c);
    const f1 = (c as any).__browseCleanup;
    expect(typeof f1).toBe("function");
    expect(() => f1()).not.toThrow();

    renderBrowse(c);
    const f2 = (c as any).__browseCleanup;
    expect(typeof f2).toBe("function");
    expect(() => { f2(); f2(); }).not.toThrow();
  });
});
