/**
 * Unit tests for the browse view — manifest entry rendering, formatting,
 * XSS safety, and DOM structure.
 *
 * Uses jsdom for DOM manipulation.  The WASM-dependent `Decoder`, router,
 * and manifest loader are mocked.
 *
 * @vitest-environment jsdom
 */

import { describe, it, expect, beforeEach, afterEach, vi, test } from "vitest";
import { entryId } from "../src/manifest";

// ── Hoisted mocks ──────────────────────────────────────────────────

const { navigate, loadManifest } = vi.hoisted(() => ({
  navigate: vi.fn(),
  loadManifest: vi.fn(),
}));

// routeHref is part of the surface browse.ts uses to keep its URL sync inside
// a subpath mount; without it the mock makes every render throw.
vi.mock("../src/router", () => ({ navigate, routeHref: (p: string) => p }));
vi.mock("../src/manifest", async (importOriginal) => {
  const mod = await importOriginal<typeof import("../src/manifest")>();
  return { ...mod, loadManifest };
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
    // The real Decoder exposes free() to release wasm resources; loadThumbnail
    // calls it in a finally block, so the mock must provide it.
    free() {}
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

import { renderBrowse, BROWSE_PAGE_SIZE, loadSheet, SheetPrefetcher } from "../src/browse";
import { resetBrowsePreferences } from "zmbc-web-player-shared/user-preferences";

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
  // Filter preferences persist via saveBrowsePreferences (module-cached
  // `ensurePrefs` + localStorage); reset them so a filter clicked in one
  // test (e.g. the multi-platform suite) cannot leak into the next test's
  // restore + applyFilters pass.
  resetBrowsePreferences();
  // Cards render metadata straight from the manifest entry; thumbnails are
  // <img>/Image loads (no fetch — browse cards skip the HEAD probe). Stub
  // fetch so unit tests never touch the network.
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue({ ok: false }));
});

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.innerHTML = "";
});

// ═══════════════════════════════════════════════════════════════════
describe("renderBrowse DOM structure", () => {
  it("renders heading, nav links, import zone, grid", () => {
    loadManifest.mockResolvedValue({ version: 1, entries: [] });
    const c = makeContainer();
    renderBrowse(c);
    expect(c.querySelector("h1")?.textContent).toContain("lowres");
    // Navigation (Player/Encode/About) moved into the settings popup; the
    // header keeps only the auth button and the gear mount point.
    expect(c.querySelector(".browse-nav")?.textContent).not.toContain("Player");
    expect(c.querySelector(".browse-nav")?.textContent).not.toContain("Encode");
    expect(c.querySelector(".browse-nav #settings-slot")).not.toBeNull();
    expect(c.querySelector("#grid")).not.toBeNull();
    expect(c.querySelector("#featured-section")).not.toBeNull();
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

  it("shows the catalog offline page when loadManifest rejects", async () => {
    loadManifest.mockRejectedValue(new Error("Network error"));
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const page = c.querySelector(".offline-page");
    expect(page).not.toBeNull();
    // Big about-style logo + friendly message + retry button.
    expect(page!.querySelector(".about-logo-3d")?.textContent).toBe("lowres");
    expect(page!.querySelector(".offline-title")?.textContent).toContain("Catalog offline");
    expect(page!.querySelector("#offline-retry")).not.toBeNull();
  });

  it("re-renders the browse view when the retry button is clicked", async () => {
    loadManifest.mockRejectedValueOnce(new Error("Network error"));
    loadManifest.mockResolvedValueOnce({ version: 1, entries: [] });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    expect(c.querySelector(".offline-page")).not.toBeNull();

    (c.querySelector("#offline-retry") as HTMLButtonElement).click();
    await flush(4);
    expect(c.querySelector(".offline-page")).toBeNull();
    expect(c.querySelector("#grid")).not.toBeNull();
    expect(c.querySelector("#grid")!.textContent).toContain("Your collection is empty");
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

  it("renders every credited group name on the card", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{
        url: "groups.zmbc",
        title: "Group Demo",
        group: "Primary",
        groups: ["Primary", "Co-Op", "Primary"],
      }],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    expect(c.querySelector(".card-group")?.textContent).toBe("by Primary, Co-Op");
  });

  it("falls back to the legacy group field when groups are absent", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{ url: "legacy.zmbc", title: "Legacy Demo", group: "Old Group" }],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    expect(c.querySelector(".card-group")?.textContent).toBe("by Old Group");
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

  it("card is a link with the correct href to the entry's stable id", async () => {
    const url = "https://example.com/foo.zmbc";
    loadManifest.mockResolvedValue({ version: 1, entries: [{ url, title: "X" }] });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const card = c.querySelector(".card") as HTMLAnchorElement;
    expect(card.tagName).toBe("A");
    expect(card.href).toContain(`/watch?v=${encodeURIComponent(entryId({ url, title: "X" }))}`);
  });

  it("thumbnail is a thumbgrid div when provided, placeholder div otherwise", async () => {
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
    expect(cards[0].querySelector(".card-thumb")!.classList.contains("thumbgrid")).toBe(true);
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
describe("multi-platform filtering", () => {
  it("lists every platform in the filter menu, including legacy platform", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "A", platforms: ["MS-DOS", "Amiga"] },
        { url: "b.zmbc", title: "B", platforms: ["C64"] },
        { url: "c.zmbc", title: "C", platform: "Amiga" },
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const menu = c.querySelector("#filter-platform-menu");
    const labels = [...menu!.querySelectorAll(".filter-option span")].map((s) => s.textContent);
    expect(labels).toEqual(expect.arrayContaining(["MS-DOS", "Amiga", "C64"]));
  });

  it("keeps a card visible when any of its platforms matches the filter", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "multi.zmbc", title: "Multi", platforms: ["MS-DOS", "Amiga"] },
        { url: "c64.zmbc", title: "C64 Only", platforms: ["C64"] },
        { url: "legacy.zmbc", title: "Legacy", platform: "Amiga" },
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    // Click the "Amiga" checkbox in the platform filter menu.
    const amiga = [...c.querySelectorAll("#filter-platform-menu .filter-option")].find(
      (l) => l.querySelector("span")?.textContent === "Amiga",
    );
    (amiga!.querySelector(".filter-check") as HTMLInputElement).click();
    await flush();
    const cards = [...c.querySelectorAll(".card")];
    const visibleTitles = cards
      .filter((card) => !card.classList.contains("filter-hidden"))
      .map((card) => card.querySelector(".card-title")?.textContent);
    // Multi matches Amiga directly, Legacy matches via the legacy field,
    // C64 Only does not.
    expect(visibleTitles).toEqual(["Multi", "Legacy"]);
  });

  it("renders a badge per platform and dedupes repeats", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "A", platforms: ["Amiga", "Amiga", "MS-DOS"] },
        { url: "b.zmbc", title: "B", platform: "C64" },
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const badges = [...c.querySelectorAll(".card")].map(
      (card) => [...card.querySelectorAll(".card-badge.platform")].map((b) => b.textContent),
    );
    expect(badges).toEqual([[ "Amiga", "MS-DOS" ], ["C64"]]);
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("multi-group support", () => {
  it("lists every group in the filter menu, including legacy group", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "A", groups: ["Fairlight", "TRSI"] },
        { url: "b.zmbc", title: "B", groups: ["Crusaders"] },
        { url: "c.zmbc", title: "C", group: "Fairlight" },
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const menu = c.querySelector("#filter-group-menu");
    const labels = [...menu!.querySelectorAll(".filter-option span")].map((s) => s.textContent);
    expect(labels).toEqual(expect.arrayContaining(["Fairlight", "TRSI", "Crusaders"]));
  });

  it("keeps a card visible when any of its groups matches the filter", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "multi.zmbc", title: "Multi", groups: ["Fairlight", "TRSI"] },
        { url: "crusaders.zmbc", title: "Crusaders Only", groups: ["Crusaders"] },
        { url: "legacy.zmbc", title: "Legacy", group: "Fairlight" },
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    // Click the "Fairlight" checkbox in the group filter menu.
    const fairlight = [...c.querySelectorAll("#filter-group-menu .filter-option")].find(
      (l) => l.querySelector("span")?.textContent === "Fairlight",
    );
    (fairlight!.querySelector(".filter-check") as HTMLInputElement).click();
    await flush();
    const cards = [...c.querySelectorAll(".card")];
    const visibleTitles = cards
      .filter((card) => !card.classList.contains("filter-hidden"))
      .map((card) => card.querySelector(".card-title")?.textContent);
    // Multi matches Fairlight directly, Legacy matches via the legacy field,
    // Crusaders Only does not.
    expect(visibleTitles).toEqual(["Multi", "Legacy"]);
  });

  it("matches text search against any credited group", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{ url: "a.zmbc", title: "A", groups: ["Fairlight", "TRSI"] }],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const input = c.querySelector("#filter-search-input") as HTMLInputElement;
    input.value = "TRSI";
    input.dispatchEvent(new Event("input"));
    await flush();
    const cards = [...c.querySelectorAll(".card")];
    const visibleTitles = cards
      .filter((card) => !card.classList.contains("filter-hidden"))
      .map((card) => card.querySelector(".card-title")?.textContent);
    expect(visibleTitles).toEqual(["A"]);
  });

  // Skipped while the uploader filter is commented out — remove when we have uploaders.
  it.skip("lists every uploader in the filter menu", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "A", uploader: "Admin User" },
        { url: "b.zmbc", title: "B", uploader: "Editor User" },
        { url: "c.zmbc", title: "C" }, // no uploader — must not appear
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const menu = c.querySelector("#filter-uploader-menu");
    const labels = [...menu!.querySelectorAll(".filter-option span")].map((s) => s.textContent);
    expect(labels).toEqual(expect.arrayContaining(["Admin User", "Editor User"]));
    expect(labels).not.toContain("C");
  });

  // Skipped while the uploader filter is commented out — remove when we have uploaders.
  it.skip("keeps a card visible when its uploader matches the filter", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "Mine", uploader: "Admin User" },
        { url: "b.zmbc", title: "Theirs", uploader: "Editor User" },
        { url: "c.zmbc", title: "Orphan" }, // no uploader — never matches
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const admin = [...c.querySelectorAll("#filter-uploader-menu .filter-option")].find(
      (l) => l.querySelector("span")?.textContent === "Admin User",
    );
    (admin!.querySelector(".filter-check") as HTMLInputElement).click();
    await flush();
    const cards = [...c.querySelectorAll(".card")];
    const visibleTitles = cards
      .filter((card) => !card.classList.contains("filter-hidden"))
      .map((card) => card.querySelector(".card-title")?.textContent);
    expect(visibleTitles).toEqual(["Mine"]);
  });

  it("matches text search against the uploader name", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{ url: "a.zmbc", title: "A", uploader: "Editor User" }],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const input = c.querySelector("#filter-search-input") as HTMLInputElement;
    input.value = "editor";
    input.dispatchEvent(new Event("input"));
    await flush();
    const cards = [...c.querySelectorAll(".card")];
    const visibleTitles = cards
      .filter((card) => !card.classList.contains("filter-hidden"))
      .map((card) => card.querySelector(".card-title")?.textContent);
    expect(visibleTitles).toEqual(["A"]);
  });

  it("renders a featured badge per credited group and dedupes repeats", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        {
          url: "feat.zmbc",
          title: "Featured",
          featured: true,
          groups: ["Fairlight", "TRSI", "Fairlight"],
        },
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const badges = [...c.querySelectorAll(".featured-badges span")].map((b) => b.textContent);
    expect(badges).toContain("Fairlight");
    expect(badges).toContain("TRSI");
    // Only one Fairlight badge despite the duplicate entry.
    expect(badges.filter((b) => b === "Fairlight")).toHaveLength(1);
  });

  it("renders a featured entry that has a thumbnail (TDZ crash blanked browse)", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{ url: "feat.zmbc", title: "Featured", featured: true, thumbnail: "feat-thumbgrid.avif" }],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    expect(c.textContent).not.toContain("Catalog offline");
    const bg = c.querySelector<HTMLElement>(".featured-slide-bg");
    expect(bg?.style.backgroundImage).toContain("feat-thumbgrid.avif");
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("party and year filtering", () => {
  it("lists every release party and release year in their filter menus", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "A", releaseParty: "The Gathering", releaseDate: "1997-03-15" },
        { url: "b.zmbc", title: "B", releaseParty: "Assembly", releaseDate: "2001" },
        { url: "c.zmbc", title: "C" }, // no release context — must not appear
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const partyMenu = c.querySelector("#filter-party-menu");
    const partyLabels = [...partyMenu!.querySelectorAll(".filter-option span")].map((s) => s.textContent);
    expect(partyLabels).toEqual(expect.arrayContaining(["The Gathering", "Assembly"]));
    expect(partyLabels).not.toContain("C");
    const yearMenu = c.querySelector("#filter-year-menu");
    const yearLabels = [...yearMenu!.querySelectorAll(".filter-option span")].map((s) => s.textContent);
    expect(yearLabels).toEqual(expect.arrayContaining(["1997", "2001"]));
  });

  it("keeps only cards whose release party matches the filter", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "Party Prod", releaseParty: "The Gathering" },
        { url: "b.zmbc", title: "Other Party", releaseParty: "Assembly" },
        { url: "c.zmbc", title: "No Party" },
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const gathering = [...c.querySelectorAll("#filter-party-menu .filter-option")].find(
      (l) => l.querySelector("span")?.textContent === "The Gathering",
    );
    (gathering!.querySelector(".filter-check") as HTMLInputElement).click();
    await flush();
    const cards = [...c.querySelectorAll(".card")];
    const visibleTitles = cards
      .filter((card) => !card.classList.contains("filter-hidden"))
      .map((card) => card.querySelector(".card-title")?.textContent);
    expect(visibleTitles).toEqual(["Party Prod"]);
  });

  it("keeps only cards whose release year matches the filter (extracted from date)", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "Nineties", releaseDate: "1997-03-15" },
        { url: "b.zmbc", title: "Bare Year", releaseDate: "1997" },
        { url: "c.zmbc", title: "Newer", releaseDate: "2001-08-20" },
        { url: "d.zmbc", title: "Dated" },
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const y1997 = [...c.querySelectorAll("#filter-year-menu .filter-option")].find(
      (l) => l.querySelector("span")?.textContent === "1997",
    );
    (y1997!.querySelector(".filter-check") as HTMLInputElement).click();
    await flush();
    const cards = [...c.querySelectorAll(".card")];
    const visibleTitles = cards
      .filter((card) => !card.classList.contains("filter-hidden"))
      .map((card) => card.querySelector(".card-title")?.textContent);
    expect(visibleTitles).toEqual(["Nineties", "Bare Year"]);
  });

  it("renders party/year chips and removes them from the dropdown state", async () => {
    // updateActiveChips defers the chip DOM build to a requestAnimationFrame
    // callback — jsdom never fires rAF, so run it synchronously for this test.
    const origRaf = window.requestAnimationFrame.bind(window);
    // Chip removal looks up the matching checkbox via CSS.escape, which
    // jsdom doesn't implement — polyfill it as an identity (safe for the
    // plain values used here).
    const cssObj = (globalThis as any).CSS;
    if (!cssObj || typeof cssObj.escape !== "function") {
      (globalThis as any).CSS = { ...(cssObj || {}), escape: (s: string) => s };
    }
    window.requestAnimationFrame = ((cb: FrameRequestCallback) => {
      cb(0);
      return 0;
    }) as typeof window.requestAnimationFrame;
    try {
      loadManifest.mockResolvedValue({
        version: 1,
        entries: [
          { url: "a.zmbc", title: "A", releaseParty: "The Gathering", releaseDate: "1997-03-15" },
          { url: "b.zmbc", title: "B", releaseParty: "Assembly", releaseDate: "2001" },
        ],
      });
      const c = makeContainer();
      renderBrowse(c);
      await flush();
      const gathering = [...c.querySelectorAll("#filter-party-menu .filter-option")].find(
        (l) => l.querySelector("span")?.textContent === "The Gathering",
      );
      (gathering!.querySelector(".filter-check") as HTMLInputElement).click();
      await flush();
      // Party chip appears; removing it restores the "All" radio.
      const chip = c.querySelector(".filter-chip[data-category=\"party\"]") as HTMLElement;
      expect(chip).not.toBeNull();
      (chip.querySelector(".filter-chip-remove") as HTMLButtonElement).click();
      await flush();
      const menu = c.querySelector("#filter-party-menu");
      const allRadio = menu!.querySelector('input[type="radio"]') as HTMLInputElement;
      expect(allRadio.checked).toBe(true);
      const cards = [...c.querySelectorAll(".card")];
      const visibleTitles = cards
        .filter((card) => !card.classList.contains("filter-hidden"))
        .map((card) => card.querySelector(".card-title")?.textContent);
      expect(visibleTitles).toEqual(["A", "B"]);
    } finally {
      window.requestAnimationFrame = origRaf;
    }
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("thumbgrid card display (selected cell at rest)", () => {
  // Fixed 8-col grid: 10 GOPs of 100 frames each (1000 total) — the cell
  // count equals the manifest `gopCount`; no layout.json sidecar exists.
  const GOP_COUNT = 10;
  const FRAME_COUNT = 1000;

  /** `new Image()` double: records every sheet load; tests settle it. */
  class FakeImage {
    static made: FakeImage[] = [];
    onload: (() => void) | null = null;
    onerror: (() => void) | null = null;
    decoding = "";
    attrs: Record<string, string> = {};
    src = "";
    constructor() { FakeImage.made.push(this); }
    setAttribute(k: string, v: string) { this.attrs[k] = v; }
    decode() { return Promise.resolve(); }
  }
  const sheetLoads = (url: string) => FakeImage.made.filter((i) => i.src === url);

  let fetchMock: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    FakeImage.made = [];
    vi.stubGlobal("Image", FakeImage);
    fetchMock = vi.fn(async () => ({ ok: false }));
    vi.stubGlobal("fetch", fetchMock);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  // Each test uses DISTINCT URLs: the grid + sheet caches are module-level.
  async function renderThumbgridCard(
    thumbnail: string,
    url: string,
    extra: Record<string, unknown> = {},
  ) {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{
        url, title: "V", thumbnail,
        gopCount: GOP_COUNT, frameCount: FRAME_COUNT, ...extra,
      }],
    });
    document.body.innerHTML = ""; // views resolve ids document-wide
    const c = makeContainer();
    renderBrowse(c);
    await flush(6);
    const card = c.querySelector(".card") as HTMLElement;
    const thumb = c.querySelector(".card-thumb") as HTMLElement;
    const poster = thumb.querySelector("img.card-poster") as HTMLImageElement | null;
    return { c, card, thumb, poster };
  }

  it("paints the poster first and starts the selected-cell sheet load immediately", async () => {
    const sheet = "https://x.com/p1-thumbgrid.avif";
    const { thumb, poster } = await renderThumbgridCard(sheet, "https://x.com/p1.zmbc");
    expect(poster?.getAttribute("src")).toBe("https://x.com/p1.thumb.avif");
    expect(poster?.getAttribute("loading")).toBe("lazy");
    expect(poster?.getAttribute("decoding")).toBe("async");
    expect([poster?.getAttribute("width"), poster?.getAttribute("height")]).toEqual(["320", "240"]);
    // The sheet is the card's resting image: requested without any hover.
    expect(sheetLoads(sheet)).toHaveLength(1);
    expect(thumb.getAttribute("style")).toBeNull(); // poster still covers it
    expect(fetchMock).not.toHaveBeenCalled(); // no HEAD probe
  });

  it("shows the picked cell at rest, hides the poster, then scrubs on hover", async () => {
    const sheet = "https://x.com/p2-thumbgrid.avif";
    const { card, thumb } = await renderThumbgridCard(sheet, "https://x.com/p2.zmbc", { thumbnailGop: 3 });
    card.getBoundingClientRect = () =>
      ({ left: 0, top: 0, width: 200, height: 100, right: 200, bottom: 100 } as DOMRect);

    // Never hovered: the sheet was loaded for the resting card.
    expect(sheetLoads(sheet)).toHaveLength(1);
    card.dispatchEvent(new MouseEvent("mousemove", { clientX: 130, clientY: 10 }));
    expect(thumb.classList.contains("scrubbing")).toBe(false); // poster stays
    expect(thumb.style.backgroundImage).toBe("");

    sheetLoads(sheet)[0].onload!();
    await flush(4);
    expect(thumb.style.backgroundImage).toContain("p2-thumbgrid.avif");
    // 10 cells → 8 cols × 2 rows → 800% × 200% sheet.
    expect(thumb.style.backgroundSize).toBe("800% 200%");
    // GOP 3 of 10 → cell 3 → col 3 → 3/7 (the pick, not cell 0).
    expect(thumb.style.backgroundPosition).toBe(`${(3 / 7) * 100}% 0%`);
    expect(thumb.classList.contains("sheet-ready")).toBe(true);

    // Hover at 65% width → frame 649 → GOP 6 → col 6 → 6/7 → 85.714% 0%.
    card.dispatchEvent(new MouseEvent("mousemove", { clientX: 130, clientY: 10 }));
    expect(thumb.classList.contains("scrubbing")).toBe(true);
    expect(thumb.style.backgroundPosition).toBe(`${(6 / 7) * 100}% 0%`);
    card.dispatchEvent(new MouseEvent("mouseleave"));
    expect(thumb.classList.contains("scrubbing")).toBe(false);
    expect(thumb.style.backgroundPosition).toBe(`${(3 / 7) * 100}% 0%`);
  });

  it("never fetches the same sheet twice (hover, focus, prefetch)", async () => {
    const sheet = "https://x.com/p3-thumbgrid.avif";
    const { card } = await renderThumbgridCard(sheet, "https://x.com/p3.zmbc");
    card.dispatchEvent(new Event("pointerenter"));
    card.dispatchEvent(new Event("focus"));
    card.dispatchEvent(new Event("pointerenter"));
    void loadSheet(sheet, true); // an idle prefetch of the same sheet
    expect(sheetLoads(sheet)).toHaveLength(1);
  });

  it("uses the configured thumbnailGop / thumbnailKeyframe as the default cell", async () => {
    for (const [i, extra, col] of [
      [4, { thumbnailGop: 5, thumbnailKeyframe: 999 }, 5], // GOP wins over keyframe
      [5, { thumbnailKeyframe: 350 }, 3], // frame 350 → GOP 3
    ] as const) {
      const sheet = `https://x.com/p${i}-thumbgrid.avif`;
      const { card, thumb } = await renderThumbgridCard(sheet, `https://x.com/p${i}.zmbc`, extra);
      card.dispatchEvent(new Event("pointerenter"));
      sheetLoads(sheet)[0].onload!();
      await flush(4);
      expect(thumb.style.backgroundPosition).toBe(`${(col / 7) * 100}% 0%`);
    }
  });

  it("falls back poster → sheet → placeholder", async () => {
    const sheet = "https://x.com/p6-thumbgrid.avif";
    const { thumb, poster } = await renderThumbgridCard(sheet, "https://x.com/p6.zmbc");
    poster!.dispatchEvent(new Event("error")); // legacy: no poster yet
    expect(thumb.querySelector("img")).toBeNull();
    sheetLoads(sheet)[0].onload!();
    await flush(4);
    expect(thumb.style.backgroundSize).toBe("800% 200%");
    expect(thumb.classList.contains("thumbgrid")).toBe(true);

    const missing = "https://x.com/p7-thumbgrid.avif";
    const r = await renderThumbgridCard(missing, "https://x.com/p7.zmbc");
    r.poster!.dispatchEvent(new Event("error"));
    sheetLoads(missing)[0].onerror!();
    await flush(4);
    expect(r.thumb.classList.contains("placeholder")).toBe(true);
    expect(fetchMock).not.toHaveBeenCalled(); // no HEAD probe anywhere
  });

  it("legacy entry without gopCount shows the whole sheet (no cell sizing)", async () => {
    const sheet = "https://x.com/p8-thumbgrid.avif";
    const { thumb, poster } = await renderThumbgridCard(sheet, "https://x.com/p8.zmbc", { gopCount: undefined });
    poster!.dispatchEvent(new Event("error"));
    sheetLoads(sheet)[0].onload!();
    await flush(4);
    expect(thumb.style.backgroundImage).toContain("p8-thumbgrid.avif");
    expect(thumb.style.backgroundSize).toBe("");
  });

  describe("SheetPrefetcher", () => {
    let ioCallback: IntersectionObserverCallback | null;
    let idleQueue: Array<() => void>;
    const runIdle = async () => {
      while (idleQueue.length) idleQueue.shift()!();
      await flush(4);
    };
    const see = (el: Element, isIntersecting: boolean) =>
      ioCallback!([{ target: el, isIntersecting } as IntersectionObserverEntry], {} as IntersectionObserver);

    beforeEach(() => {
      ioCallback = null;
      idleQueue = [];
      vi.stubGlobal("IntersectionObserver", class {
        constructor(cb: IntersectionObserverCallback) { ioCallback = cb; }
        observe() {}
        disconnect() {}
      });
      vi.stubGlobal("requestIdleCallback", (fn: () => void) => idleQueue.push(fn));
    });
    afterEach(() => {
      Object.defineProperty(navigator, "connection", { value: undefined, configurable: true });
    });

    it("prefetches in-viewport sheets at low priority, at most 2 at a time", async () => {
      const pf = new SheetPrefetcher();
      const els = [0, 1, 2, 3].map(() => document.createElement("div"));
      els.forEach((el, i) => pf.observe(el, `https://x.com/q${i}-thumbgrid.avif`));
      els.forEach((el) => see(el, true));
      await runIdle();
      expect(FakeImage.made.map((i) => i.src)).toEqual([
        "https://x.com/q0-thumbgrid.avif", "https://x.com/q1-thumbgrid.avif",
      ]);
      expect(FakeImage.made[0].attrs.fetchpriority).toBe("low");
      see(els[3], false); // left the viewport while queued → skipped
      FakeImage.made[0].onload!();
      await flush(4);
      await runIdle();
      expect(FakeImage.made.map((i) => i.src)).toEqual([
        "https://x.com/q0-thumbgrid.avif", "https://x.com/q1-thumbgrid.avif", "https://x.com/q2-thumbgrid.avif",
      ]);
      pf.stop(); // __browseCleanup: queued work is dropped
      FakeImage.made[1].onload!();
      await flush(4);
      await runIdle();
      expect(FakeImage.made).toHaveLength(3);
    });

    it("does nothing on Save-Data or slow connections", async () => {
      for (const connection of [{ saveData: true }, { effectiveType: "3g" }, { effectiveType: "2g" }]) {
        Object.defineProperty(navigator, "connection", { value: connection, configurable: true });
        expect(SheetPrefetcher.allowed()).toBe(false);
        ioCallback = null;
        const pf = new SheetPrefetcher();
        pf.observe(document.createElement("div"), "https://x.com/slow-thumbgrid.avif");
        expect(ioCallback).toBeNull(); // no observer at all
        await runIdle();
      }
      expect(FakeImage.made).toHaveLength(0);
      Object.defineProperty(navigator, "connection", { value: { effectiveType: "4g" }, configurable: true });
      expect(SheetPrefetcher.allowed()).toBe(true);
    });
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("card metadata from the manifest entry", () => {
  // Cards render metadata straight from the manifest entry — the catalog writer
  // merges the `.meta.json` sidecar into manifest.json, so the browse page
  // never fetches per-video sidecars.
  async function renderCard(entry: Record<string, unknown> = {}) {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{ url: "https://x.com/m.zmbc", title: "Manifest Title", ...entry }],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    return c;
  }

  it("renders the manifest title directly (no sidecar upgrade)", async () => {
    const c = await renderCard();
    expect(c.querySelector(".card-title")?.textContent).toBe("Manifest Title");
  });

  it("renders platform badges from the manifest", async () => {
    const c = await renderCard({ platforms: ["MS-DOS", "Amiga"] });
    const badges = [...c.querySelectorAll(".card-badge.platform")].map((b) => b.textContent);
    expect(badges).toEqual(["MS-DOS", "Amiga"]);
  });

  it("renders the group attribution from the manifest", async () => {
    const c = await renderCard({ groups: ["Fairlight", "TRSI"] });
    expect(c.querySelector(".card-group")?.textContent).toBe("by Fairlight, TRSI");
  });

  it("renders a type badge from the manifest", async () => {
    const c = await renderCard({ type: "demo" });
    expect(c.querySelector(".card-badge.type")?.textContent).toBe("demo");
  });

  it("renders a year badge from the manifest releaseDate", async () => {
    const c = await renderCard({ releaseDate: "1997-03-15" });
    expect(c.querySelector(".card-badge.year")?.textContent).toBe("1997");
  });

  it("leaves the card without platform/type/year badges when the manifest carries none", async () => {
    const c = await renderCard();
    expect(c.querySelector(".card-badge.platform")).toBeNull();
    expect(c.querySelector(".card-badge.type")).toBeNull();
    expect(c.querySelector(".card-badge.year")).toBeNull();
    expect(c.querySelector(".card-group")).toBeNull();
  });

  it("labels the container kind ZMBC by default", async () => {
    const c = await renderCard();
    expect(c.querySelector(".card-badge.media")?.textContent).toBe("ZMBC");
  });

  it("labels an av1_mkv rendition AV1", async () => {
    const c = await renderCard({ mediaType: "av1_mkv", url: "https://x.com/m.mkv" });
    const badge = c.querySelector(".card-badge.media");
    expect(badge?.textContent).toBe("AV1");
    expect(badge?.classList.contains("av1")).toBe(true);
  });

  it("infers an AV1 rendition from an .mkv url when mediaType is absent", async () => {
    const c = await renderCard({ url: "https://x.com/m.mkv" });
    expect(c.querySelector(".card-badge.media")?.textContent).toBe("AV1");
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
    // Text-node contexts (title, description, tags) are HTML-escaped.
    expect(html).not.toContain("<b>bold</b>");
    expect(html).not.toContain("<img onerror");
    expect(html).toContain("&lt;script&gt;");

    // The edit-button aria-label is set via setAttribute with the RAW title
    // — HTML-escaping it would double-encode "&" for screen readers.
    // An attribute value is inert: it is never
    // re-parsed as HTML, even though HTML serialization leaves "<" / ">"
    // unescaped inside attribute values. Assert the value round-trips and
    // that the script payload never appears as a parsed element.
    const editBtn = c.querySelector<HTMLElement>(".card-edit");
    expect(editBtn?.getAttribute("aria-label")).toBe(
      "Edit metadata for <script>alert(1)</script>",
    );
    // The only `<script` in the serialized HTML is inside that attribute.
    const scriptOccurrences = html.match(/<script/g) ?? [];
    expect(scriptOccurrences.length).toBe(1);
  });

  it("escapes non-numeric catalog values in the card + featured meta line", async () => {
    // Manifest fields are typed but never validated: a string width/height
    // passes formatMeta's truthy checks and lands in innerHTML.
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{
        url: "x.zmbc",
        title: "M",
        featured: true,
        width: "<img src=x onerror=alert(1)>",
        height: 200,
        pixelFormat: "<b>pf</b>",
      }],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    expect(c.querySelector(".card-meta img, .card-meta b")).toBeNull();
    expect(c.querySelector(".featured-meta-text img, .featured-meta-text b")).toBeNull();
    expect(c.querySelector(".card-meta")?.textContent).toContain("<img src=x onerror=alert(1)>×200");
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

// ═══════════════════════════════════════════════════════════════════
describe("browse pagination", () => {
  const P = BROWSE_PAGE_SIZE;

  function makeMany(n: number) {
    return Array.from({ length: n }, (_, i) => ({
      url: `https://x.com/v${i + 1}.zmbc`,
      title: `Title ${i + 1}`,
    }));
  }

  it("renders only the first page of cards, not the whole catalog", async () => {
    loadManifest.mockResolvedValue({ version: 1, entries: makeMany(200) });
    const c = makeContainer();
    renderBrowse(c);
    await flush(4);
    expect(c.querySelectorAll(".card")).toHaveLength(P);
    expect(c.querySelector(".card-title")?.textContent).toBe("Title 1");
    const pag = c.querySelector("#browse-pagination") as HTMLElement;
    expect(pag.hidden).toBe(false);
    expect(pag.querySelector(".page-range")?.textContent).toContain(`1–${P} of 200`);
  });

  it("page buttons render the following window", async () => {
    loadManifest.mockResolvedValue({ version: 1, entries: makeMany(200) });
    const c = makeContainer();
    renderBrowse(c);
    await flush(4);

    (c.querySelector('.page-num[data-page="2"]') as HTMLElement).click();
    await flush(4);
    expect(c.querySelectorAll(".card")).toHaveLength(P);
    expect(c.querySelector(".card-title")?.textContent).toBe(`Title ${P + 1}`);
    expect(c.querySelector(".page-range")?.textContent).toContain(`${P + 1}–${2 * P} of 200`);
    expect(c.querySelector('.page-num[data-page="2"]')?.classList.contains("active")).toBe(true);
  });

  it("next button advances to the (short) last page", async () => {
    loadManifest.mockResolvedValue({ version: 1, entries: makeMany(200) });
    const c = makeContainer();
    renderBrowse(c);
    await flush(4);

    (c.querySelector('.page-btn[data-page="next"]') as HTMLElement).click();
    await flush(4);
    (c.querySelector('.page-btn[data-page="next"]') as HTMLElement).click();
    await flush(4);
    expect(c.querySelectorAll(".card")).toHaveLength(200 - 2 * P);
    expect(c.querySelector(".card-title")?.textContent).toBe(`Title ${2 * P + 1}`);
    expect(c.querySelector(".page-range")?.textContent).toContain(`of 200`);
    expect((c.querySelector('.page-btn[data-page="next"]') as HTMLButtonElement).disabled).toBe(true);
  });

  it("hides the pagination bar when everything fits on one page", async () => {
    loadManifest.mockResolvedValue({ version: 1, entries: makeMany(3) });
    const c = makeContainer();
    renderBrowse(c);
    await flush(4);
    expect(c.querySelectorAll(".card")).toHaveLength(3);
    expect((c.querySelector("#browse-pagination") as HTMLElement).hidden).toBe(true);
  });

  it("filtering resets to page 1 and pages only the matches", async () => {
    loadManifest.mockResolvedValue({ version: 1, entries: makeMany(200) });
    const c = makeContainer();
    renderBrowse(c);
    await flush(4);
    // Move off page 1 first.
    (c.querySelector('.page-btn[data-page="next"]') as HTMLElement).click();
    await flush(4);
    expect(c.querySelectorAll(".card")).toHaveLength(P);

    // A search matching a single title resets to page 1 with just that card.
    const input = c.querySelector("#filter-search-input") as HTMLInputElement;
    input.value = "Title 199";
    input.dispatchEvent(new Event("input"));
    await flush(4);
    const cards = [...c.querySelectorAll(".card")];
    expect(cards).toHaveLength(1);
    expect(cards[0].querySelector(".card-title")?.textContent).toBe("Title 199");
    expect((c.querySelector("#browse-pagination") as HTMLElement).hidden).toBe(true);
    expect(c.querySelector("#filter-count")?.textContent).toContain("1 / 200");
  });

  it("disables prev on the first page", async () => {
    loadManifest.mockResolvedValue({ version: 1, entries: makeMany(200) });
    const c = makeContainer();
    renderBrowse(c);
    await flush(4);
    expect((c.querySelector('.page-btn[data-page="prev"]') as HTMLButtonElement).disabled).toBe(true);
    expect((c.querySelector('.page-btn[data-page="next"]') as HTMLButtonElement).disabled).toBe(false);
  });

  it("starts on the page requested via the URL", async () => {
    loadManifest.mockResolvedValue({ version: 1, entries: makeMany(200) });
    const c = makeContainer();
    renderBrowse(c, { page: 2 });
    await flush(4);
    expect(c.querySelectorAll(".card")).toHaveLength(P);
    expect(c.querySelector(".card-title")?.textContent).toBe(`Title ${P + 1}`);
    expect(c.querySelector(".page-range")?.textContent).toContain(`${P + 1}–${2 * P} of 200`);
  });

  it("clamps an out-of-range URL page to the last page", async () => {
    loadManifest.mockResolvedValue({ version: 1, entries: makeMany(200) });
    const c = makeContainer();
    renderBrowse(c, { page: 999 });
    await flush(4);
    expect(c.querySelectorAll(".card")).toHaveLength(200 - 2 * P);
    expect(c.querySelector(".card-title")?.textContent).toBe(`Title ${2 * P + 1}`);
  });

  it("a filter change after a URL page resets to page 1", async () => {
    loadManifest.mockResolvedValue({ version: 1, entries: makeMany(200) });
    const c = makeContainer();
    renderBrowse(c, { page: 2 });
    await flush(4);
    expect(c.querySelector(".card-title")?.textContent).toBe(`Title ${P + 1}`);
    const input = c.querySelector("#filter-search-input") as HTMLInputElement;
    input.value = "Title 199";
    input.dispatchEvent(new Event("input"));
    await flush(4);
    expect(c.querySelectorAll(".card")).toHaveLength(1);
    expect(c.querySelector(".card-title")?.textContent).toBe("Title 199");
  });

  it("keeps the page in the URL when navigating pages", async () => {
    loadManifest.mockResolvedValue({ version: 1, entries: makeMany(200) });
    const c = makeContainer();
    renderBrowse(c);
    await flush(4);
    (c.querySelector('.page-num[data-page="2"]') as HTMLElement).click();
    await flush(4);
    expect(window.location.search).toBe("?page=2");
  });

  it("applies a URL-provided search filter and writes changes back", async () => {
    loadManifest.mockResolvedValue({ version: 1, entries: makeMany(200) });
    const c = makeContainer();
    renderBrowse(c, { filters: { query: "Title 199" } });
    await flush(4);
    expect(c.querySelectorAll(".card")).toHaveLength(1);
    expect(c.querySelector(".card-title")?.textContent).toBe("Title 199");
    // The URL query must be reflected in the search input, not just state.
    expect((c.querySelector("#filter-search-input") as HTMLInputElement).value).toBe("Title 199");

    // Typing a different search updates the URL (q + page reset to 1).
    const input = c.querySelector("#filter-search-input") as HTMLInputElement;
    input.value = "Title 5";
    input.dispatchEvent(new Event("input"));
    await flush(4);
    const params = new URLSearchParams(window.location.search.slice(1));
    // The search state is normalized to lowercase (onSearch), so the URL
    // carries the normalized query. Page 1 is implicit (not in URL).
    expect(params.get("q")).toBe("title 5");
    expect(params.has("page")).toBe(false);
    // "Title 5" matches Title 5, 50..59 → 11 cards.
    expect(c.querySelectorAll(".card")).toHaveLength(11);
  });

  it("applies URL-provided platform filters", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "Amiga Demo", platforms: ["Amiga"] },
        { url: "b.zmbc", title: "C64 Demo", platforms: ["C64"] },
        { url: "c.zmbc", title: "Both", platforms: ["Amiga", "C64"] },
      ],
    });
    const c = makeContainer();
    renderBrowse(c, { filters: { platforms: ["Amiga"] } });
    await flush(4);
    const titles = [...c.querySelectorAll(".card-title")].map((el) => el.textContent);
    expect(titles).toEqual(["Amiga Demo", "Both"]);
  });

  it("writes multi-value filters to the URL", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "A", platforms: ["Amiga"], groups: ["Fairlight"] },
        { url: "b.zmbc", title: "B", platforms: ["C64"], groups: ["Crusaders"] },
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush(4);
    const amiga = [...c.querySelectorAll("#filter-platform-menu .filter-option")].find(
      (l) => l.querySelector("span")?.textContent === "Amiga",
    );
    (amiga!.querySelector(".filter-check") as HTMLInputElement).click();
    await flush(4);
    const params = new URLSearchParams(window.location.search.slice(1));
    expect(params.getAll("platform")).toEqual(["Amiga"]);
  });

  // Skipped while the uploader filter is commented out — remove when we have uploaders.
  it.skip("writes an uploader filter to the URL", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "A", uploader: "Admin User" },
        { url: "b.zmbc", title: "B", uploader: "Editor User" },
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush(4);
    const admin = [...c.querySelectorAll("#filter-uploader-menu .filter-option")].find(
      (l) => l.querySelector("span")?.textContent === "Admin User",
    );
    (admin!.querySelector(".filter-check") as HTMLInputElement).click();
    await flush(4);
    const params = new URLSearchParams(
      window.location.hash.slice(window.location.hash.indexOf("?") + 1),
    );
    expect(params.getAll("uploader")).toEqual(["Admin User"]);
  });

  it("applies a URL-provided uploader filter", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "Mine", uploader: "Admin User" },
        { url: "b.zmbc", title: "Theirs", uploader: "Editor User" },
      ],
    });
    const c = makeContainer();
    renderBrowse(c, { filters: { uploaders: ["Admin User"] } });
    await flush(4);
    const titles = [...c.querySelectorAll(".card-title")].map((el) => el.textContent);
    expect(titles).toEqual(["Mine"]);
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("URL/pref-driven filters restore dropdown UI state", () => {
  it("checks the party/year boxes and unchecks \"All\" for URL-provided filters", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "A", releaseParty: "The Gathering", releaseDate: "1997-03-15" },
        { url: "b.zmbc", title: "B", releaseParty: "Assembly", releaseDate: "2001" },
      ],
    });
    const c = makeContainer();
    renderBrowse(c, { filters: { parties: ["The Gathering"], years: ["1997"] } });
    await flush(4);

    // The active party is checked, the inactive one is not.
    const partyCb = c.querySelector('#filter-party-menu input[value="The Gathering"]') as HTMLInputElement;
    expect(partyCb.checked).toBe(true);
    const assemblyCb = c.querySelector('#filter-party-menu input[value="Assembly"]') as HTMLInputElement;
    expect(assemblyCb.checked).toBe(false);
    // "All" radio is unchecked while a specific filter is active.
    const partyAll = c.querySelector('#filter-party-menu input[type="radio"]') as HTMLInputElement;
    expect(partyAll.checked).toBe(false);

    // Same for the year menu.
    const y1997 = c.querySelector('#filter-year-menu input[value="1997"]') as HTMLInputElement;
    expect(y1997.checked).toBe(true);
    const y2001 = c.querySelector('#filter-year-menu input[value="2001"]') as HTMLInputElement;
    expect(y2001.checked).toBe(false);

    // Both URL filters (party + year) combined leave exactly the one card
    // matching both — filtering itself is covered elsewhere; the point of
    // this test is that the dropdown UI state mirrors the URL.
    const cards = [...c.querySelectorAll(".card")];
    expect(cards).toHaveLength(1);
  });

  it("checks boxes for restored saved preferences as well", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "A", releaseParty: "The Gathering" },
        { url: "b.zmbc", title: "B", releaseParty: "Assembly" },
      ],
    });
    // Persist a party preference, then render without URL filters — the
    // dropdown must reflect the restored preference (populateMenu reads the
    // effective _filterState, which is seeded from getBrowsePreferences).
    const { saveBrowsePreferences } = await import("zmbc-web-player-shared/user-preferences");
    saveBrowsePreferences({
      query: "",
      platforms: [],
      types: [],
      groups: [],
      uploaders: [],
      parties: ["Assembly"],
      years: [],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush(4);
    const assemblyCb = c.querySelector('#filter-party-menu input[value="Assembly"]') as HTMLInputElement;
    expect(assemblyCb.checked).toBe(true);
  });
});
