/**
 * @vitest-environment node
 *
 * Unit tests for the slow-link download store:
 *
 *   - `selectEvictions()` — the ordering policy, which is the only decision
 *     in the module that can be wrong without a browser.
 *   - the no-IndexedDB path (this environment) — every call must degrade to
 *     "nothing cached" instead of throwing, because private mode and blocked
 *     storage reach it in a real browser.
 *
 * The store itself is exercised against a real IndexedDB by
 * `tests/watch-slow-link.spec.ts` in the web platform.
 */
import { describe, expect, it } from "vitest";
import {
  MAX_CACHE_TOTAL_BYTES,
  readCachedFile,
  selectEvictions,
  storeCachedFile,
} from "./stream-cache";

const entry = (url: string, size: number, storedAt: number) => ({ url, size, storedAt });

describe("selectEvictions", () => {
  it("evicts nothing while the store fits", () => {
    const entries = [entry("a", 100, 1), entry("b", 100, 2)];
    expect(selectEvictions(entries, 1000, "b")).toEqual([]);
  });

  it("evicts oldest first until the total fits", () => {
    const entries = [entry("new", 400, 30), entry("old", 400, 10), entry("mid", 400, 20)];
    // 1200 bytes over a 900 cap: the oldest single entry closes the gap.
    expect(selectEvictions(entries, 900, "new")).toEqual(["old"]);
  });

  it("never evicts the entry that was just written", () => {
    const entries = [entry("new", 900, 1), entry("old", 900, 5)];
    // The kept entry is also the oldest — it must survive anyway.
    expect(selectEvictions(entries, 900, "new")).toEqual(["old"]);
  });

  it("only counts the entry itself when it is the only one", () => {
    expect(selectEvictions([entry("solo", MAX_CACHE_TOTAL_BYTES + 1, 1)], MAX_CACHE_TOTAL_BYTES, "solo")).toEqual([]);
  });
});

describe("without IndexedDB", () => {
  it("reads as a miss rather than throwing", async () => {
    expect(typeof indexedDB).toBe("undefined");
    await expect(readCachedFile("https://example.test/a.zmbc")).resolves.toBeNull();
  });

  it("reports the copy as not stored", async () => {
    await expect(storeCachedFile("https://example.test/a.zmbc", new ArrayBuffer(16))).resolves.toBe(false);
  });
});
