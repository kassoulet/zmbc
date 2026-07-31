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

import { loadManifest } from "../src/manifest";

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
});
