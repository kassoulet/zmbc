/**
 * Admin Stats tab: the operator report caps its stored lists at 200, so the
 * headings must show the uncapped `orphan_count` / `missing_count`.
 *
 * @vitest-environment jsdom
 */
import { describe, it, expect, vi, afterEach } from "vitest";

vi.mock("../src/router", () => ({ navigate: vi.fn(), routeHref: (p: string) => p }));
vi.mock("../src/media-base", () => ({ apiBase: () => "https://api.example" }));

import { loadReport } from "../src/admin";

afterEach(() => vi.unstubAllGlobals());

async function render(report: Record<string, unknown>): Promise<string> {
  vi.stubGlobal("fetch", vi.fn(async () => ({ ok: true, json: async () => report })));
  const el = document.createElement("div");
  await loadReport(el, "GET");
  return el.textContent ?? "";
}

describe("admin bucket-sweep report", () => {
  const base = { run_at: 1, scanned: 9, orphans: [{ key: "a", size: 1 }], missing: ["m"] };

  it("shows the uncapped totals", async () => {
    const text = await render({ ...base, orphan_count: 512, missing_count: 300 });
    expect(text).toContain("Unregistered files (512)");
    expect(text).toContain("Catalogued but missing (300)");
  });

  it("falls back to the list lengths for older reports", async () => {
    const text = await render(base);
    expect(text).toContain("Unregistered files (1)");
    expect(text).toContain("Catalogued but missing (1)");
  });
});
