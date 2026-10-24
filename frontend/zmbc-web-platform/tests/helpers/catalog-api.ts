import type { Page } from "@playwright/test";

/** One manifest-style fixture entry (what these specs always wrote). */
interface FakeEntry {
  url: string;
  title: string;
  [field: string]: unknown;
}

/**
 * Serve `/api/catalog` — the database-backed catalog, which is the only one the
 * SPA reads — from fixture entries written in the old manifest shape. Each
 * entry becomes a catalog row keyed by its `url`.
 */
export async function mockCatalog(
  page: Page,
  entries: FakeEntry[],
  extra: { title?: string; description?: string } = {},
): Promise<void> {
  const rows = entries.map((e, i) => ({
    object_key: e.url,
    status: "done",
    size: 0,
    moderated: false,
    catalog_version: 1,
    visibility: "public",
    title: e.title,
    id: typeof e.id === "string" ? e.id : `fixture-${i}`,
    thumbnail: typeof e.thumbnail === "string" ? e.thumbnail : undefined,
    frame_count: typeof e.frameCount === "number" ? e.frameCount : undefined,
    gop_count: typeof e.gopCount === "number" ? e.gopCount : undefined,
  }));
  await page.route("**/api/catalog**", async (route) => {
    // Only the listing: a spec's own PATCH /api/catalog/<key> mock must still see its request.
    if (route.request().method() !== "GET") return route.fallback();
    const id = new URL(route.request().url()).searchParams.get("id");
    const list = id ? rows.filter((r) => r.id === id) : rows;
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        ...extra,
        entries: list,
        total: list.length,
        limit: 5000,
        offset: 0,
        catalog_version: 1,
      }),
    });
  });
}
