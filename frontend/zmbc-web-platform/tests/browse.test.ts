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

vi.mock("../src/router", () => ({ navigate }));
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

import { renderBrowse, BROWSE_PAGE_SIZE } from "../src/browse";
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
  // Cards fire a best-effort `.meta.json` sidecar fetch to upgrade their
  // title + badges (group/platform/type/year) from the real metadata
  // (upgradeCardMeta). Stub fetch so unit tests never touch the network;
  // per-describe suites (thumbgrid, title/metadata upgrade) override this
  // stub with their own mock.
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
    expect(c.querySelector(".browse-nav")?.textContent).toContain("Player");
    expect(c.querySelector(".browse-nav")?.textContent).toContain("Encode");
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

  it("card click triggers navigate with the entry's stable id", async () => {
    const url = "https://example.com/foo.zmbc";
    loadManifest.mockResolvedValue({ version: 1, entries: [{ url, title: "X" }] });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    (c.querySelector(".card") as HTMLElement).click();
    expect(navigate).toHaveBeenCalledWith(
      `/watch?id=${encodeURIComponent(entryId({ url, title: "X" }))}`,
    );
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

  it("lists every owner in the filter menu", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "A", owner: "Admin User" },
        { url: "b.zmbc", title: "B", owner: "Editor User" },
        { url: "c.zmbc", title: "C" }, // no owner — must not appear
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const menu = c.querySelector("#filter-owner-menu");
    const labels = [...menu!.querySelectorAll(".filter-option span")].map((s) => s.textContent);
    expect(labels).toEqual(expect.arrayContaining(["Admin User", "Editor User"]));
    expect(labels).not.toContain("C");
  });

  it("keeps a card visible when its owner matches the filter", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "Mine", owner: "Admin User" },
        { url: "b.zmbc", title: "Theirs", owner: "Editor User" },
        { url: "c.zmbc", title: "Orphan" }, // no owner — never matches
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush();
    const admin = [...c.querySelectorAll("#filter-owner-menu .filter-option")].find(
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

  it("matches text search against the owner name", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{ url: "a.zmbc", title: "A", owner: "Editor User" }],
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
describe("thumbgrid card display", () => {
  // Fixed 8-col grid: 10 GOPs of 100 frames each (1000 total) — the cell
  // count equals the manifest `gopCount`; no layout.json sidecar exists.
  const GOP_COUNT = 10;
  const FRAME_COUNT = 1000;

  let fetchMock: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    // The loader only HEAD-probes the grid AVIF (fixed geometry); no
    // .layout.json is ever fetched.
    fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (init?.method === "HEAD") {
        return { ok: true };
      }
      if (url.includes(".meta.json")) {
        return { ok: false };
      }
      return { ok: false };
    });
    vi.stubGlobal("fetch", fetchMock);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  // Each test uses a DISTINCT video URL: the thumbgrid + keyframe lookups
  // are memoized per-URL module-level caches, so sharing a URL across tests
  // with different fetch mocks would serve a stale cached promise.
  async function renderThumbgridCard(
    thumbnail: string,
    url = "https://x.com/v1.zmbc",
    extra: Record<string, unknown> = {},
  ) {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{
        url, title: "V", thumbnail,
        gopCount: GOP_COUNT, frameCount: FRAME_COUNT, ...extra,
      }],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush(6);
    return c;
  }

  it("shows the FIRST cell by default (no keyframe configured)", async () => {
    const c = await renderThumbgridCard("https://x.com/v-thumbgrid.avif", "https://x.com/v1.zmbc");
    const thumb = c.querySelector(".card-thumb.thumbgrid") as HTMLElement;
    expect(thumb).not.toBeNull();
    // 10 cells → 8 cols × 2 rows → 800% × 200% sheet; first cell at 0% 0%.
    expect(thumb.style.backgroundSize).toBe("800% 200%");
    expect(thumb.style.backgroundPosition).toBe("0% 0%");
  });

  it("shows the cell for the configured thumbnail_keyframe", async () => {
    // GOP 3 covers frames 300-399 → cell col 3, row 0 → 3/7 → 42.857% 0%.
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      if (init?.method === "HEAD") {
        return { ok: true };
      }
      if (url.includes(".meta.json")) {
        return { ok: true, json: async () => ({ thumbnail_keyframe: 350 }) };
      }
      return { ok: false };
    });
    const c = await renderThumbgridCard("https://x.com/v-thumbgrid.avif", "https://x.com/v2.zmbc");
    const thumb = c.querySelector(".card-thumb.thumbgrid") as HTMLElement;
    expect(thumb.style.backgroundPosition).toBe(`${(3 / 7) * 100}% 0%`);
  });

  it("shows the cell for the configured thumbnail_gop (preferred over keyframe)", async () => {
    // `thumbnail_gop` maps 1:1 to a cell — GOP 5 → col 5, row 0 → 5/7 →
    // 71.43% 0% — and wins over a legacy `thumbnail_keyframe`.
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      if (init?.method === "HEAD") {
        return { ok: true };
      }
      if (url.includes(".meta.json")) {
        return { ok: true, json: async () => ({ thumbnail_gop: 5, thumbnail_keyframe: 999 }) };
      }
      return { ok: false };
    });
    const c = await renderThumbgridCard("https://x.com/v-thumbgrid.avif", "https://x.com/v4.zmbc");
    const thumb = c.querySelector(".card-thumb.thumbgrid") as HTMLElement;
    expect(thumb.style.backgroundPosition).toBe(`${(5 / 7) * 100}% 0%`);
  });

  it("scrubs to a cell matching the horizontal hover position", async () => {
    const c = await renderThumbgridCard("https://x.com/v-thumbgrid.avif", "https://x.com/v3.zmbc");
    const thumb = c.querySelector(".card-thumb.thumbgrid") as HTMLElement;
    const card = c.querySelector(".card") as HTMLElement;

    // 1000 total frames, 100 per GOP. Hover at 65% width → frame 649 →
    // GOP 6 (frames 600-699) → col 6, row 0 → 6/7 → 85.714% 0%.
    card.getBoundingClientRect = () =>
      ({ left: 0, top: 0, width: 200, height: 100, right: 200, bottom: 100 } as DOMRect);
    card.dispatchEvent(new MouseEvent("mousemove", { clientX: 130, clientY: 10 }));
    expect(thumb.style.backgroundPosition).toBe(`${(6 / 7) * 100}% 0%`);

    // mouseleave restores the default (first) cell.
    card.dispatchEvent(new MouseEvent("mouseleave"));
    expect(thumb.style.backgroundPosition).toBe("0% 0%");
  });

  it("falls back to whole-image cover when the grid is missing (404)", async () => {
    fetchMock.mockImplementation(async () => ({ ok: false }));
    const c = await renderThumbgridCard("https://x.com/plain.png", "https://x.com/plain.zmbc");
    const thumb = c.querySelector(".card-thumb.thumbgrid") as HTMLElement;
    // No grid: element keeps the CSS default (cover of whole image) and
    // no cell sizing is applied.
    expect(thumb.style.backgroundSize).toBe("");
    expect(thumb.style.backgroundPosition).toBe("");
  });

  it("falls back to whole-image cover when the entry has no gopCount", async () => {
    // Distinct thumbnail URL (the per-URL grid cache would otherwise
    // serve the grid built by an earlier test).
    const c = await renderThumbgridCard(
      "https://x.com/nogop-thumbgrid.avif",
      "https://x.com/nogop.zmbc",
      { gopCount: undefined },
    );
    const thumb = c.querySelector(".card-thumb.thumbgrid") as HTMLElement;
    expect(thumb.style.backgroundSize).toBe("");
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("card title upgrade from the .meta.json sidecar", () => {
  let fetchMock: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    fetchMock = vi.fn(async (url: string) => {
      if (url.includes(".meta.json")) {
        return { ok: true, json: async () => ({ title: "The Real Title" }) };
      }
      return { ok: false };
    });
    vi.stubGlobal("fetch", fetchMock);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  // Distinct video URLs per test — the sidecar fetch is memoized per URL.
  async function renderCard(url: string, title: string) {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{ url, title }],
    });
    const c = makeContainer();
    renderBrowse(c);
    // The upgrade chain (fetch → json → DOM write) spans several microtask
    // ticks on top of the render flow — flush generously.
    await flush(20);
    return c;
  }

  // Distinct URLs from the thumbgrid suite — the sidecar fetch is memoized
  // per URL at module level, so reusing one there would serve its cached
  // null and defeat the title upgrade.
  it("replaces a filename-derived manifest title with the real sidecar title", async () => {
    const c = await renderCard("https://x.com/t1.zmbc", "My_File_Name");
    expect(c.querySelector(".card-title")?.textContent).toBe("The Real Title");
  });

  it("keeps the manifest title when the sidecar is missing", async () => {
    fetchMock.mockImplementation(async () => ({ ok: false }));
    const c = await renderCard("https://x.com/t2.zmbc", "Kept Title");
    expect(c.querySelector(".card-title")?.textContent).toBe("Kept Title");
  });

  it("keeps the manifest title when it already matches the sidecar", async () => {
    const c = await renderCard("https://x.com/t3.zmbc", "The Real Title");
    expect(c.querySelector(".card-title")?.textContent).toBe("The Real Title");
  });

  it("ignores a blank sidecar title", async () => {
    fetchMock.mockImplementation(async (url: string) => {
      if (url.includes(".meta.json")) {
        return { ok: true, json: async () => ({ title: "   " }) };
      }
      return { ok: false };
    });
    const c = await renderCard("https://x.com/t4.zmbc", "Blank Sidecar");
    expect(c.querySelector(".card-title")?.textContent).toBe("Blank Sidecar");
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("card metadata upgrade from the .meta.json sidecar", () => {
  let fetchMock: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    fetchMock = vi.fn(async (url: string) => {
      if (url.includes(".meta.json")) {
        return {
          ok: true,
          json: async () => ({
            title: "Real Title",
            groups: ["Fairlight", "TRSI"],
            platforms: ["MS-DOS", "Amiga"],
            type: "demo",
            releaseDate: "1997-03-15",
          }),
        };
      }
      return { ok: false };
    });
    vi.stubGlobal("fetch", fetchMock);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  // Distinct video URLs per test — the sidecar fetch is memoized per URL.
  async function renderCard(url: string, entry: Record<string, unknown> = {}) {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [{ url, title: "Filename_Title", ...entry }],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush(20);
    return c;
  }

  it("fills platform badges from the sidecar when the manifest has none", async () => {
    const c = await renderCard("https://x.com/m1.zmbc");
    const badges = [...c.querySelectorAll(".card-badge.platform")].map((b) => b.textContent);
    expect(badges).toEqual(["MS-DOS", "Amiga"]);
  });

  it("fills the group attribution from the sidecar", async () => {
    const c = await renderCard("https://x.com/m2.zmbc");
    expect(c.querySelector(".card-group")?.textContent).toBe("by Fairlight, TRSI");
  });

  it("adds a year badge from the sidecar releaseDate", async () => {
    const c = await renderCard("https://x.com/m3.zmbc");
    expect(c.querySelector(".card-badge.year")?.textContent).toBe("1997");
  });

  it("adds a type badge from the sidecar", async () => {
    const c = await renderCard("https://x.com/m4.zmbc");
    expect(c.querySelector(".card-badge.type")?.textContent).toBe("demo");
  });

  it("merges sidecar values without duplicating what the manifest already has", async () => {
    const c = await renderCard("https://x.com/m5.zmbc", {
      platforms: ["Amiga"],
      groups: ["Fairlight"],
      type: "demo",
    });
    const platforms = [...c.querySelectorAll(".card-badge.platform")].map((b) => b.textContent);
    expect(platforms).toEqual(["Amiga", "MS-DOS"]);
    expect(c.querySelector(".card-group")?.textContent).toBe("by Fairlight, TRSI");
  });

  it("keeps a manifest releaseDate year when the sidecar has none", async () => {
    fetchMock.mockImplementation(async (url: string) => {
      if (url.includes(".meta.json")) {
        return { ok: true, json: async () => ({ title: "T" }) };
      }
      return { ok: false };
    });
    const c = await renderCard("https://x.com/m6.zmbc", { releaseDate: "2001-08-20" });
    expect(c.querySelector(".card-badge.year")?.textContent).toBe("2001");
  });

  it("leaves the card without badges when neither manifest nor sidecar has any", async () => {
    fetchMock.mockImplementation(async (url: string) => {
      if (url.includes(".meta.json")) {
        return { ok: true, json: async () => ({ title: "T" }) };
      }
      return { ok: false };
    });
    const c = await renderCard("https://x.com/m7.zmbc");
    expect(c.querySelector(".card-badges")).toBeNull();
    expect(c.querySelector(".card-group")).toBeNull();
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
    // — HTML-escaping it would double-encode "&" for screen readers
    // (OPUS-REVIEW finding 9a). An attribute value is inert: it is never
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
    expect(window.location.hash).toBe("#/browse?page=2");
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
    const params = new URLSearchParams(
      window.location.hash.slice(window.location.hash.indexOf("?") + 1),
    );
    // The search state is normalized to lowercase (onSearch), so the URL
    // carries the normalized query.
    expect(params.get("q")).toBe("title 5");
    expect(params.get("page")).toBe("1");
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
    const params = new URLSearchParams(
      window.location.hash.slice(window.location.hash.indexOf("?") + 1),
    );
    expect(params.getAll("platform")).toEqual(["Amiga"]);
  });

  it("writes an owner filter to the URL", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "A", owner: "Admin User" },
        { url: "b.zmbc", title: "B", owner: "Editor User" },
      ],
    });
    const c = makeContainer();
    renderBrowse(c);
    await flush(4);
    const admin = [...c.querySelectorAll("#filter-owner-menu .filter-option")].find(
      (l) => l.querySelector("span")?.textContent === "Admin User",
    );
    (admin!.querySelector(".filter-check") as HTMLInputElement).click();
    await flush(4);
    const params = new URLSearchParams(
      window.location.hash.slice(window.location.hash.indexOf("?") + 1),
    );
    expect(params.getAll("owner")).toEqual(["Admin User"]);
  });

  it("applies a URL-provided owner filter", async () => {
    loadManifest.mockResolvedValue({
      version: 1,
      entries: [
        { url: "a.zmbc", title: "Mine", owner: "Admin User" },
        { url: "b.zmbc", title: "Theirs", owner: "Editor User" },
      ],
    });
    const c = makeContainer();
    renderBrowse(c, { filters: { owners: ["Admin User"] } });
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
      owners: [],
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
