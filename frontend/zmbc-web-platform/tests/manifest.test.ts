/**
 * Unit tests for `loadManifest()` in `src/manifest.ts`.
 *
 * Regression coverage for the latent gap where `title` / `description`
 * from the manifest JSON were silently dropped from the returned object,
 * making the `applyHeader()` override (styled h1 logo → plain title text)
 * impossible for downstream forks that supply a title.
 *
 * @vitest-environment jsdom
 */

import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";

import { invalidateCatalog, loadManifest, resetManifestCache, entryPlatforms, entryGroups, entryId, titleSlug, loadEntryById } from "../src/manifest";

// ── fetch stub ───────────────────────────────────────────────────────

function stubFetch(body: unknown): void {
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue({
    ok: true,
    status: 200,
    json: async () => body,
  }));
}

beforeEach(() => {
  vi.unstubAllGlobals();
  // loadManifest memoizes per resolved URL — many tests reuse
  // "/manifest.json" with different fetch bodies, so drop the cache between
  // tests or a stale entry would be served.
  resetManifestCache();
});

afterEach(() => {
  vi.unstubAllGlobals();
});

// ═══════════════════════════════════════════════════════════════════
describe("loadManifest", () => {
  it("propagates title and description to the returned manifest", async () => {
    stubFetch({
      version: 1,
      title: "My Archive",
      description: "Best captures",
      entries: [],
    });

    const manifest = await loadManifest("/manifest.json");
    expect(manifest.title).toBe("My Archive");
    expect(manifest.description).toBe("Best captures");
  });

  it("leaves title/description undefined when the manifest omits them", async () => {
    stubFetch({ version: 1, entries: [] });

    const manifest = await loadManifest("/manifest.json");
    expect(manifest.title).toBeUndefined();
    expect(manifest.description).toBeUndefined();
  });

  it("keeps entry fields intact alongside title/description", async () => {
    stubFetch({
      version: 1,
      title: "A",
      entries: [{ url: "https://media.example.com/a.zmbc", title: "Entry A" }],
    });

    const manifest = await loadManifest("https://media.example.com/manifest.json");
    expect(manifest.title).toBe("A");
    expect(manifest.entries).toHaveLength(1);
    expect(manifest.entries[0].title).toBe("Entry A");
  });

  it("throws on unsupported manifest version", async () => {
    stubFetch({ version: 99, entries: [] });

    await expect(loadManifest("/manifest.json")).rejects.toThrow(
      /Unsupported manifest version/,
    );
  });

  it("throws on missing entries array", async () => {
    stubFetch({ version: 1 });

    await expect(loadManifest("/manifest.json")).rejects.toThrow(
      /missing the 'entries' array/,
    );
  });

  it("memoizes per resolved URL — a second call reuses the first fetch", async () => {
    stubFetch({ version: 1, entries: [] });

    const first = await loadManifest("/manifest.json");
    const second = await loadManifest("/manifest.json");

    expect(fetch).toHaveBeenCalledTimes(1);
    expect(second).toBe(first);
  });

  it("dedupes concurrent calls to the same URL into one fetch", async () => {
    // watch.ts fires _loadSidecar + _loadServerThumbgrid back-to-back at
    // init — both call loadManifest() before either resolves. The in-flight
    // promise must be shared, not started twice.
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true, status: 200, json: async () => ({ version: 1, entries: [] }),
    });
    vi.stubGlobal("fetch", fetchMock);

    const [a, b] = await Promise.all([
      loadManifest("/manifest.json"),
      loadManifest("/manifest.json"),
    ]);

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(a).toBe(b);
  });

  it("does not cache failures — the next call retries the fetch", async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce({ ok: false, status: 500 })
      .mockResolvedValueOnce({
        ok: true, status: 200, json: async () => ({ version: 1, entries: [] }),
      });
    vi.stubGlobal("fetch", fetchMock);

    await expect(loadManifest("/manifest.json")).rejects.toThrow(/HTTP 500/);
    const manifest = await loadManifest("/manifest.json");

    expect(manifest.entries).toEqual([]);
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });
});

// ═══════════════════════════════════════════════════════════════════
// Default manifest URL — same-origin vs. static host + object store.
describe("loadManifest default URL", () => {
  afterEach(() => {
    delete window.ZMBC_MEDIA_BASE_URL;
  });

  it("resolves the catalog key relative to the page when media is same-origin", async () => {
    stubFetch({ version: 1, entries: [] });

    await loadManifest();

    expect(fetch).toHaveBeenCalledWith(
      "./lowres-stream/manifest.json",
      expect.anything(),
    );
  });

  it("fetches the catalog key from the media base when one is configured", async () => {
    // Without this the bundled public/manifest.json copy would be served by
    // the static host and silently shadow the real catalog. The manifest is
    // a bucket object under the media prefix, so it is fetched at its key
    // (lowres-stream/manifest.json), never at the store root.
    window.ZMBC_MEDIA_BASE_URL = "https://media.example.org/";
    stubFetch({ version: 1, entries: [] });

    await loadManifest();

    expect(fetch).toHaveBeenCalledWith(
      "https://media.example.org/lowres-stream/manifest.json",
      expect.anything(),
    );
  });

  it("keeps cross-origin entry URLs absolute", async () => {
    // Mirrors what the catalog pipeline writes: baseUrl "/" (store root)
    // with root-relative entry URLs, so entries resolve against the store
    // root even though the manifest itself lives under the media prefix.
    window.ZMBC_MEDIA_BASE_URL = "https://media.example.org";
    stubFetch({
      version: 1,
      baseUrl: "/",
      entries: [
        { url: "lowres-stream/a.zmbc", title: "A", thumbnail: "lowres-stream/a.avif" },
      ],
    });

    const manifest = await loadManifest();

    // toRelative() strips the origin only for same-origin URLs, so these must
    // survive intact — a relative path would hit the static host, not the
    // object store.
    expect(manifest.entries[0].url).toBe(
      "https://media.example.org/lowres-stream/a.zmbc",
    );
    expect(manifest.entries[0].thumbnail).toBe(
      "https://media.example.org/lowres-stream/a.avif",
    );
  });
});

describe("entryPlatforms", () => {
  it("prefers the multi-value platforms array", () => {
    expect(entryPlatforms({ url: "a.zmbc", title: "A", platforms: ["MS-DOS", "Amiga"] })).toEqual([
      "MS-DOS",
      "Amiga",
    ]);
  });

  it("falls back to the legacy single platform field", () => {
    expect(entryPlatforms({ url: "b.zmbc", title: "B", platform: "C64" })).toEqual(["C64"]);
  });

  it("returns an empty list when neither field is present", () => {
    expect(entryPlatforms({ url: "c.zmbc", title: "C" })).toEqual([]);
  });

  it("ignores an empty platforms array and uses platform instead", () => {
    expect(entryPlatforms({ url: "d.zmbc", title: "D", platforms: [], platform: "DOS" })).toEqual(["DOS"]);
  });
});

describe("titleSlug", () => {
  it("lowercases and collapses runs of non-alphanumerics to dashes", () => {
    expect(titleSlug("  Astral_Blur 2: The  Return!  ")).toBe("astral-blur-2-the-return");
  });

  it("caps at 48 chars and falls back to 'video' for empty slugs", () => {
    expect(titleSlug("x".repeat(100))).toHaveLength(48);
    expect(titleSlug("!!!")).toBe("video");
  });
});

describe("entryId", () => {
  it("returns the persisted id when present", () => {
    expect(entryId({ url: "a.zmbc", title: "A", id: "my-vid-ab12" })).toBe("my-vid-ab12");
  });

  it("derives a deterministic slug+hash id for entries without one", () => {
    const entry = { url: "lowres-stream/astral_001.zmbc", title: "Astral Blur" };
    expect(entryId(entry)).toMatch(/^astral-blur-[0-9a-f]{4}$/);
    // Deterministic: the same entry always yields the same id.
    expect(entryId(entry)).toBe(entryId({ ...entry }));
  });

  it("matches the backend make_media_id for the same title+url", () => {
    // Reference value computed with the Python FNV-1a algorithm shared by
    // zmbc-s3-presign, zmbc-encode-farm and catalog-sync.
    expect(entryId({ url: "lowres-stream/astral_001.zmbc", title: "Astral Blur" })).toBe(
      "astral-blur-d6fe",
    );
  });

  it("produces distinct ids for distinct urls with the same title", () => {
    const a = entryId({ url: "lowres-stream/a.zmbc", title: "Demo" });
    const b = entryId({ url: "lowres-stream/b.zmbc", title: "Demo" });
    expect(a).not.toBe(b);
    expect(a).toMatch(/^demo-[0-9a-f]{4}$/);
    expect(b).toMatch(/^demo-[0-9a-f]{4}$/);
  });
});

describe("loadEntryById", () => {
  it("finds an entry by its persisted id", async () => {
    stubFetch({ version: 1, entries: [{ url: "https://media.example.org/a.zmbc", title: "A", id: "vid-a" }] });
    const entry = await loadEntryById("vid-a");
    expect(entry?.url).toBe("https://media.example.org/a.zmbc");
  });

  it("finds an entry via the deterministic fallback id (legacy manifest)", async () => {
    // Absolute URL: the loader keeps cross-origin URLs unchanged, so the
    // fallback id derives from the same url the lookup is computed against.
    const entry = { url: "https://media.example.org/lowres-stream/demo.zmbc", title: "My Demo" };
    stubFetch({ version: 1, entries: [entry] });
    const found = await loadEntryById(entryId(entry));
    expect(found?.title).toBe("My Demo");
  });

  it("returns undefined for an unknown id", async () => {
    stubFetch({ version: 1, entries: [{ url: "a.zmbc", title: "A", id: "vid-a" }] });
    expect(await loadEntryById("nope-0000")).toBeUndefined();
  });
});

describe("entryGroups", () => {
  it("prefers the multi-value groups array", () => {
    expect(entryGroups({ url: "a.zmbc", title: "A", groups: ["Fairlight", "TRSI"] })).toEqual([
      "Fairlight",
      "TRSI",
    ]);
  });

  it("falls back to the legacy single group field", () => {
    expect(entryGroups({ url: "b.zmbc", title: "B", group: "Crusaders" })).toEqual(["Crusaders"]);
  });

  it("returns an empty list when neither field is present", () => {
    expect(entryGroups({ url: "c.zmbc", title: "C" })).toEqual([]);
  });

  it("ignores an empty groups array and uses group instead", () => {
    expect(entryGroups({ url: "d.zmbc", title: "D", groups: [], group: "Razor" })).toEqual(["Razor"]);
  });

  it("filters empty/whitespace entries and trims the rest", () => {
    expect(entryGroups({ url: "e.zmbc", title: "E", groups: ["", "  ", " Fairlight ", "TRSI"] })).toEqual([
      "Fairlight",
      "TRSI",
    ]);
  });

  it("falls back to group when groups contains only blanks", () => {
    expect(entryGroups({ url: "f.zmbc", title: "F", groups: [" ", ""], group: "Razor" })).toEqual([
      "Razor",
    ]);
  });
});

// ═══════════════════════════════════════════════════════════════════
describe("loadManifest (Worker catalog)", () => {
  afterEach(() => {
    delete (window as any).ZMBC_API_BASE_URL;
    delete (window as any).ZMBC_MEDIA_BASE_URL;
  });

  it("resolves bare object keys against the media base", async () => {
    // A bare key fetched same-origin hits the SPA fallback (200 text/html),
    // which the streaming decoder reports as "No seek index found".
    (window as any).ZMBC_API_BASE_URL = "https://api.example";
    (window as any).ZMBC_MEDIA_BASE_URL = "https://media.example";
    stubFetch({
      total: 1,
      catalog_version: 1,
      entries: [{
        object_key: "lowres-stream/u/user_a/x.zmbc",
        thumbnail: "lowres-stream/u/user_a/x-thumbgrid.avif",
        title: "x",
        visibility: "public",
      }],
    });

    const [entry] = (await loadManifest()).entries;
    expect(entry.url).toBe("https://media.example/lowres-stream/u/user_a/x.zmbc");
    expect(entry.thumbnail).toBe("https://media.example/lowres-stream/u/user_a/x-thumbgrid.avif");
  });

  it("shows a just-uploaded video: invalidateCatalog refetches past every cache, once", async () => {
    (window as any).ZMBC_API_BASE_URL = "https://api.example";
    const body = (n: number) => ({
      total: n,
      limit: 5000,
      catalog_version: n,
      entries: Array.from({ length: n }, (_, i) => ({
        object_key: `v${i}.zmbc`, title: `v${i}`, visibility: "public",
      })),
    });
    const bodies = [body(1), body(2), body(2)];
    const urls: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      urls.push(url);
      return { ok: true, status: 200, json: async () => bodies.shift() };
    }));

    expect((await loadManifest()).entries).toHaveLength(1);
    // Memoized: the browse page re-entered after an upload would still see 1.
    expect((await loadManifest()).entries).toHaveLength(1);
    expect(urls).toHaveLength(1);

    invalidateCatalog();
    expect((await loadManifest()).entries).toHaveLength(2);
    expect(urls[1]).toMatch(/\?all=1&fresh=\d+$/);

    // One-shot: later loads are ordinary cacheable ones again.
    resetManifestCache();
    await loadManifest();
    expect(urls[2]).toBe("https://api.example/api/catalog?all=1");
  });

  it("maps the catalog's `type` field (not `type_`)", async () => {
    (window as any).ZMBC_API_BASE_URL = "https://api.example";
    stubFetch({
      total: 1,
      catalog_version: 1,
      entries: [{ object_key: "a.zmbc", title: "a", visibility: "public", type: "64k" }],
    });
    const [entry] = (await loadManifest()).entries;
    expect(entry.type).toBe("64k");
  });

  it("loads the whole catalog in one `?all=1` request", async () => {
    (window as any).ZMBC_API_BASE_URL = "https://api.example";
    stubFetch({ total: 1, limit: 5000, offset: 0, catalog_version: 1, entries: [{ object_key: "a.zmbc", title: "a", visibility: "public" }] });
    expect((await loadManifest()).entries).toHaveLength(1);
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(vi.mocked(fetch).mock.calls[0][0]).toBe("https://api.example/api/catalog?all=1");
  });

  it("pages past a `?all=1` response that fills the server cap", async () => {
    (window as any).ZMBC_API_BASE_URL = "https://api.example";
    const row = (k: string) => ({ object_key: k, title: k, visibility: "public" });
    const pages = [
      { total: 2, limit: 2, offset: 0, catalog_version: 1, entries: [row("a.zmbc"), row("b.zmbc")] },
      { total: 3, limit: 200, offset: 2, catalog_version: 1, entries: [row("c.zmbc")] },
    ];
    vi.stubGlobal("fetch", vi.fn(async () => ({ ok: true, status: 200, json: async () => pages.shift() })));
    expect((await loadManifest()).entries.map((e) => e.title)).toEqual(["a.zmbc", "b.zmbc", "c.zmbc"]);
    expect(vi.mocked(fetch).mock.calls.map((c) => c[0])).toEqual([
      "https://api.example/api/catalog?all=1",
      "https://api.example/api/catalog?limit=200&offset=2",
    ]);
  });

  it("resolves `#/watch?id=` with one `?id=` lookup, not the whole catalog", async () => {
    (window as any).ZMBC_API_BASE_URL = "https://api.example";
    stubFetch({ total: 1, limit: 1, offset: 0, catalog_version: 1, entries: [{ object_key: "a.zmbc", id: "vid-a", title: "A", visibility: "public" }] });
    expect((await loadEntryById("vid-a"))?.title).toBe("A");
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(vi.mocked(fetch).mock.calls[0][0]).toBe("https://api.example/api/catalog?id=vid-a&limit=1");
  });

  it("falls back to the catalog when the `?id=` lookup misses (legacy derived id)", async () => {
    (window as any).ZMBC_API_BASE_URL = "https://api.example";
    const legacy = { object_key: "lowres-stream/demo.zmbc", title: "My Demo", visibility: "public" };
    // A Worker without `?id=` support lists instead: the id check rejects it.
    stubFetch({ total: 1, limit: 5000, offset: 0, catalog_version: 1, entries: [legacy] });
    const derived = entryId({ url: `${window.location.origin}/${legacy.object_key}`, title: legacy.title });
    expect((await loadEntryById(derived))?.title).toBe("My Demo");
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it("stops on an empty page even when `total` claims more", async () => {
    (window as any).ZMBC_API_BASE_URL = "https://api.example";
    stubFetch({ total: 1_000_000, catalog_version: 1, entries: [] });
    expect((await loadManifest()).entries).toEqual([]);
    expect(fetch).toHaveBeenCalledTimes(1);
  });
});
