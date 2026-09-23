/**
 * @vitest-environment jsdom
 *
 * Unit tests for the user-preferences module — localStorage-backed
 * watch history and browse filter preferences.
 *
 * Covers:
 *   1. Default state (no localStorage)
 *   2. localStorage read/write round-trip
 *   3. Watch history: markWatched, hasWatched, removeFromHistory,
 *      clearWatchHistory, LRU eviction, ordering
 *   4. Browse preferences: save, get, reset
 *   5. Version migration (stale schema → reset to defaults)
 *   6. Defensive validation (corrupt data, localStorage throws)
 *
 * NOTE: Every test re-imports the module via vi.resetModules() so the
 * module-scoped `_prefs` cache starts fresh. Without this, mutations
 * leak between tests within the same file.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const STORAGE_KEY = "zmbc-preferences";

/** In-memory localStorage mock. */
let lsStore: Record<string, string> = {};

function stubLocalStorage(data?: Record<string, string>): void {
  lsStore = data ?? {};
  vi.stubGlobal("localStorage", {
    getItem: (k: string) => (k in lsStore ? lsStore[k] : null),
    setItem: (k: string, v: string) => { lsStore[k] = String(v); },
    removeItem: (k: string) => { delete lsStore[k]; },
    clear: () => { lsStore = {}; },
    get length() { return Object.keys(lsStore).length; },
    key: (i: number) => Object.keys(lsStore)[i] ?? null,
  });
}

/** Seed localStorage with valid preferences data (before module load). */
function seedPrefs(data: unknown): void {
  lsStore[STORAGE_KEY] = JSON.stringify(data);
}

/**
 * Dynamic module import helper.
 * Call `reset()` in beforeEach to get a fresh module instance per test.
 */
type Mod = typeof import("./user-preferences");
let mod: Mod | null = null;

async function reset(): Promise<void> {
  vi.resetModules();
  mod = await import("./user-preferences");
}

beforeEach(() => {
  stubLocalStorage();
  return reset();
});

afterEach(() => {
  vi.unstubAllGlobals();
  lsStore = {};
  mod = null;
});

// ── Default state ──────────────────────────────────────────────────────

describe("default state", () => {
  it("returns an empty watch history when nothing is stored", () => {
    expect(mod!.getWatchHistory()).toEqual([]);
  });

  it("hasWatched returns false for any URL when history is empty", () => {
    expect(mod!.hasWatched("https://example.com/video.zmbc")).toBe(false);
  });

  it("getBrowsePreferences returns defaults when nothing is stored", () => {
    const prefs = mod!.getBrowsePreferences();
    expect(prefs.query).toBe("");
    expect(prefs.platforms).toEqual([]);
    expect(prefs.types).toEqual([]);
    expect(prefs.groups).toEqual([]);
    expect(prefs.uploaders).toEqual([]);
  });

  it("does not write to localStorage on read-only access", () => {
    mod!.getWatchHistory(); // trigger lazy init
    expect(STORAGE_KEY in lsStore).toBe(false);
  });
});

// ── localStorage round-trip ────────────────────────────────────────────

describe("localStorage persistence", () => {
  it("writes to localStorage after a mutation", () => {
    mod!.markWatched("url1");
    expect(STORAGE_KEY in lsStore).toBe(true);
    const stored = JSON.parse(lsStore[STORAGE_KEY]);
    expect(stored.watchHistory).toEqual(["url1"]);
    expect(stored.version).toBe(1);
  });

  it("reads previously stored data on next module access", async () => {
    // First session: mark a URL watched.
    mod!.markWatched("url-a");
    expect(mod!.getWatchHistory()).toEqual(["url-a"]);

    // Simulate page reload: reset the module (clears in-memory _prefs).
    await reset();
    // localStorage still has the data from the previous session.
    stubLocalStorage(lsStore);

    // Fresh module load should re-read from localStorage.
    expect(mod!.getWatchHistory()).toEqual(["url-a"]);
  });

  it("survives multiple mutations", () => {
    mod!.markWatched("v1");
    mod!.markWatched("v2");
    mod!.markWatched("v3");
    const stored = JSON.parse(lsStore[STORAGE_KEY]);
    expect(stored.watchHistory).toEqual(["v3", "v2", "v1"]);
  });
});

// ── Watch history ──────────────────────────────────────────────────────

describe("watch history", () => {
  it("markWatched adds a URL to the front of the list", () => {
    mod!.markWatched("first");
    mod!.markWatched("second");
    expect(mod!.getWatchHistory()).toEqual(["second", "first"]);
  });

  it("markWatched moves an existing URL to the front", () => {
    mod!.markWatched("a");
    mod!.markWatched("b");
    mod!.markWatched("c");
    // Re-watch 'a' — it should move to front.
    mod!.markWatched("a");
    expect(mod!.getWatchHistory()).toEqual(["a", "c", "b"]);
  });

  it("markWatched is a no-op when the URL is already at the front", () => {
    mod!.markWatched("x");
    mod!.markWatched("y");
    mod!.markWatched("x"); // already at front after the first call
    expect(mod!.getWatchHistory()).toEqual(["x", "y"]);
  });

  it("hasWatched returns true for watched URLs", () => {
    mod!.markWatched("seen.it");
    expect(mod!.hasWatched("seen.it")).toBe(true);
  });

  it("hasWatched returns false for unwatched URLs", () => {
    mod!.markWatched("seen.it");
    expect(mod!.hasWatched("not.seen")).toBe(false);
  });

  it("removeFromHistory removes a URL if present", () => {
    mod!.markWatched("keep");
    mod!.markWatched("remove-me");
    mod!.removeFromHistory("remove-me");
    expect(mod!.getWatchHistory()).toEqual(["keep"]);
  });

  it("removeFromHistory does nothing for a non-existent URL", () => {
    mod!.markWatched("only");
    mod!.removeFromHistory("nonexistent");
    expect(mod!.getWatchHistory()).toEqual(["only"]);
  });

  it("clearWatchHistory empties the list", () => {
    mod!.markWatched("a");
    mod!.markWatched("b");
    mod!.clearWatchHistory();
    expect(mod!.getWatchHistory()).toEqual([]);
    expect(mod!.hasWatched("a")).toBe(false);
  });

  it("getWatchHistory returns the ordered list (most recent first)", () => {
    mod!.markWatched("z");
    mod!.markWatched("y");
    mod!.markWatched("x");
    // Re-watch 'z' moves it back to front.
    mod!.markWatched("z");
    expect(mod!.getWatchHistory()).toEqual(["z", "x", "y"]);
  });
});

// ── LRU eviction ───────────────────────────────────────────────────────

describe("LRU eviction", () => {
  it("evicts the oldest entry when history exceeds the max (500)", () => {
    // Fill history with 500 URLs (indices 0..499).
    for (let i = 0; i < 500; i++) {
      mod!.markWatched(`url-${i}`);
    }
    // The most recent is url-499, oldest is url-0.
    expect(mod!.getWatchHistory().length).toBe(500);
    expect(mod!.getWatchHistory()[0]).toBe("url-499");
    expect(mod!.getWatchHistory()[499]).toBe("url-0");

    // Adding one more should evict the oldest (url-0).
    mod!.markWatched("new-url");
    expect(mod!.getWatchHistory().length).toBe(500);
    // url-0 should be gone.
    expect(mod!.hasWatched("url-0")).toBe(false);
    // The new URL should be at the front.
    expect(mod!.getWatchHistory()[0]).toBe("new-url");
    // url-1 should now be the oldest.
    expect(mod!.getWatchHistory()[499]).toBe("url-1");
  });

  it("re-watching an existing URL does not change list length at cap", () => {
    // Fill to capacity.
    for (let i = 0; i < 500; i++) {
      mod!.markWatched(`cap-${i}`);
    }
    expect(mod!.getWatchHistory().length).toBe(500);

    // Re-watch the 3rd-from-last (index 497 → cap-3 in the original order).
    mod!.markWatched("cap-3");
    expect(mod!.getWatchHistory().length).toBe(500);
    // cap-3 should be at the front now.
    expect(mod!.getWatchHistory()[0]).toBe("cap-3");
    // The previously oldest (cap-0) should still be there (no eviction).
    expect(mod!.hasWatched("cap-0")).toBe(true);
  });
});

// ── Browse preferences ────────────────────────────────────────────────

describe("browse preferences", () => {
  it("saveBrowsePreferences persists the given preferences", () => {
    mod!.saveBrowsePreferences({
      query: "amiga demo",
      platforms: ["Amiga"],
      types: ["demo"],
      groups: ["Fairlight"],
      uploaders: ["Admin User"],
      parties: ["The Gathering"],
      years: ["1997"],
    });
    const stored = mod!.getBrowsePreferences();
    expect(stored.query).toBe("amiga demo");
    expect(stored.platforms).toEqual(["Amiga"]);
    expect(stored.types).toEqual(["demo"]);
    expect(stored.groups).toEqual(["Fairlight"]);
    expect(stored.uploaders).toEqual(["Admin User"]);
    expect(stored.parties).toEqual(["The Gathering"]);
    expect(stored.years).toEqual(["1997"]);
  });

  it("saveBrowsePreferences overwrites previous values", () => {
    mod!.saveBrowsePreferences({
      query: "old",
      platforms: [],
      types: [],
      groups: ["GroupA"],
      uploaders: ["OwnerA"],
      parties: ["Assembly"],
      years: ["2001"],
    });
    mod!.saveBrowsePreferences({
      query: "new",
      platforms: [],
      types: [],
      groups: [],
      uploaders: [],
      parties: [],
      years: [],
    });
    const stored = mod!.getBrowsePreferences();
    expect(stored.query).toBe("new");
    expect(stored.groups).toEqual([]);
    expect(stored.uploaders).toEqual([]);
  });

  it("resetBrowsePreferences restores defaults", () => {
    mod!.saveBrowsePreferences({
      query: "demo",
      platforms: ["MS-DOS"],
      types: ["intro"],
      groups: ["Group"],
      uploaders: ["Owner"],
      parties: ["Assembly"],
      years: ["2001"],
    });
    mod!.resetBrowsePreferences();
    const stored = mod!.getBrowsePreferences();
    expect(stored.query).toBe("");
    expect(stored.platforms).toEqual([]);
    expect(stored.uploaders).toEqual([]);
  });

  it("reset restores clean defaults even after the live arrays were mutated", () => {
    // browse.ts's filter handlers push into the arrays returned by
    // getBrowsePreferences() (then save). Regression: a shallow
    // `{ ...DEFAULT_BROWSE }` in reset shared the nested arrays with the
    // module default, so the first filter click permanently polluted it
    // and every later reset returned the stale platform/groups list.
    mod!.getBrowsePreferences().platforms.push("Amiga");
    mod!.getBrowsePreferences().groups.push("Fairlight");
    mod!.getBrowsePreferences().uploaders.push("Admin User");
    mod!.resetBrowsePreferences();
    const stored = mod!.getBrowsePreferences();
    expect(stored.platforms).toEqual([]);
    expect(stored.groups).toEqual([]);
    expect(stored.uploaders).toEqual([]);
    // And a second reset stays clean — nothing leaked into the default.
    mod!.getBrowsePreferences().platforms.push("C64");
    mod!.resetBrowsePreferences();
    expect(mod!.getBrowsePreferences().platforms).toEqual([]);
  });
});

// ── Player aspect + CRT ────────────────────────────────────────────────

describe("player aspect and CRT", () => {
  it("aspect defaults to auto and round-trips square", () => {
    expect(mod!.getPlayerAspect()).toBe("auto");
    mod!.savePlayerAspect("square");
    expect(mod!.getPlayerAspect()).toBe("square");
    mod!.savePlayerAspect("sideways");
    expect(mod!.getPlayerAspect()).toBe("square");
  });

  it("CRT defaults to off and round-trips tier and Deluxe choices", () => {
    expect(mod!.getPlayerCrt()).toBe("off");
    mod!.savePlayerCrt("shadow-mask");
    expect(mod!.getPlayerCrt()).toBe("shadow-mask");
    mod!.savePlayerCrt("deluxe:crt-26");
    expect(mod!.getPlayerCrt()).toBe("deluxe:crt-26");
    mod!.savePlayerCrt("<script>");
    expect(mod!.getPlayerCrt()).toBe("deluxe:crt-26");
  });

  it("Deluxe sliders are clamped on save and rejected when malformed", async () => {
    expect(mod!.getPlayerCrtDeluxe()).toBeNull();
    mod!.savePlayerCrtDeluxe({ details: 2, destruction: -1, curvature: 0.5 });
    expect(mod!.getPlayerCrtDeluxe()).toEqual({ details: 1, destruction: 0, curvature: 0.5 });
    seedPrefs({
      version: 1,
      watchHistory: [],
      browse: { query: "", platforms: [], types: [], groups: [], visibility: "public" },
      playerCrtDeluxe: { details: "x", destruction: 0, curvature: 0 },
    });
    await reset();
    expect(mod!.getPlayerCrtDeluxe()).toBeNull();
  });
});

// ── Player scaling mode ───────────────────────────────────────────────

describe("player scaling mode", () => {
  it("defaults to two-pass when nothing is stored", () => {
    expect(mod!.getPlayerScaling()).toBe("two-pass");
  });

  it("round-trips a saved mode", () => {
    mod!.savePlayerScaling("padding");
    expect(mod!.getPlayerScaling()).toBe("padding");
    mod!.savePlayerScaling("two-pass");
    expect(mod!.getPlayerScaling()).toBe("two-pass");
    mod!.savePlayerScaling("smooth");
    expect(mod!.getPlayerScaling()).toBe("smooth");
  });

  it("migrates the retired subpixel mode to two-pass, not to the default", async () => {
    // `subpixel` was removed once its fringe became display-relative. It must
    // MAP rather than fall through to DEFAULT_SCALING_MODE: a user who chose
    // it wanted a fill-the-viewport mode, and the plain fallback would drop
    // them to letterboxed `padding` — a jarring, unrelated change.
    seedPrefs({
      version: 1,
      watchHistory: [],
      browse: { query: "", platforms: [], types: [], groups: [], visibility: "public" },
      playerScaling: "subpixel",
    });
    await reset();
    expect(mod!.getPlayerScaling()).toBe("two-pass");
  });

  it("no longer accepts subpixel as a new value", () => {
    mod!.savePlayerScaling("padding");
    mod!.savePlayerScaling("subpixel");
    expect(mod!.getPlayerScaling()).toBe("padding");
  });

  it("ignores invalid modes and keeps the previous value", () => {
    mod!.savePlayerScaling("two-pass");
    mod!.savePlayerScaling("crispy-4k" as any);
    expect(mod!.getPlayerScaling()).toBe("two-pass");
  });

  it("falls back to two-pass when persisted data carries an unknown mode", async () => {
    seedPrefs({
      version: 1,
      watchHistory: [],
      browse: { query: "", platforms: [], types: [], groups: [], visibility: "public" },
      playerScaling: "teleport",
    });
    await reset();
    expect(mod!.getPlayerScaling()).toBe("two-pass");
  });

  it("tolerates legacy persisted data without the field", async () => {
    seedPrefs({
      version: 1,
      watchHistory: [],
      browse: { query: "", platforms: [], types: [], groups: [], visibility: "public" },
    });
    await reset();
    expect(mod!.getPlayerScaling()).toBe("two-pass");
  });
});

// ── Streaming fetch policy ─────────────────────────────────────────────

describe("streaming fetch policy", () => {
  it("defaults to an empty policy (decoder defaults) when nothing is stored", () => {
    expect(mod!.getFetchPolicy()).toEqual({});
  });

  it("round-trips a saved policy", () => {
    mod!.saveFetchPolicy({ minUndecodedGops: 4, minBatchFetchSize: 256 * 1024 });
    expect(mod!.getFetchPolicy()).toEqual({
      minUndecodedGops: 4,
      minBatchFetchSize: 256 * 1024,
      maxBatchFetchBytes: 8 * 1024 * 1024, // normalized: missing cap filled in
    });
  });

  it("persists across a module reload (localStorage round-trip)", async () => {
    mod!.saveFetchPolicy({ minUndecodedGops: 8 });
    await reset();
    expect(mod!.getFetchPolicy().minUndecodedGops).toBe(8);
  });

  it("clamps out-of-range values on save", () => {
    mod!.saveFetchPolicy({ minUndecodedGops: 0, minBatchFetchSize: 32 });
    const p = mod!.getFetchPolicy();
    expect(p.minUndecodedGops).toBe(1);
    expect(p.minBatchFetchSize).toBeGreaterThanOrEqual(1024);
  });

  it("tolerates legacy persisted data without the field", async () => {
    seedPrefs({
      version: 1,
      watchHistory: [],
      browse: { query: "", platforms: [], types: [], groups: [], visibility: "public" },
    });
    await reset();
    expect(mod!.getFetchPolicy()).toEqual({});
  });
});

// ── Version migration ──────────────────────────────────────────────────

describe("version migration", () => {
  it("resets to defaults when the stored version does not match", async () => {
    // Seed BEFORE reset(), so the module reads stale data on first load.
    seedPrefs({
      version: 999, // unknown version
      watchHistory: ["should", "be", "ignored"],
      browse: { query: "stale", platforms: [], types: [], groups: [], visibility: "unlisted" },
    });
    await reset(); // reload module — will read seeded data and reject it
    expect(mod!.getWatchHistory()).toEqual([]);
    expect(mod!.getBrowsePreferences().query).toBe("");
  });

  it("resets to defaults when stored data has no version field", async () => {
    seedPrefs({
      watchHistory: ["orphan"],
      browse: { query: "legacy", platforms: [], types: [], groups: [], visibility: "public" },
    });
    await reset();
    expect(mod!.getWatchHistory()).toEqual([]);
  });
});

// ── Defensive validation ──────────────────────────────────────────────

describe("defensive validation", () => {
  it("resets to defaults when watchHistory is not an array", async () => {
    seedPrefs({
      version: 1,
      watchHistory: "not-an-array",
      browse: { query: "", platforms: [], types: [], groups: [], visibility: "public" },
    });
    await reset();
    expect(mod!.getWatchHistory()).toEqual([]);
  });

  it("resets to defaults when browse is not an object", async () => {
    seedPrefs({
      version: 1,
      watchHistory: [],
      browse: null,
    });
    await reset();
    expect(mod!.getBrowsePreferences().query).toBe("");
  });

  it("resets to defaults on malformed JSON", async () => {
    stubLocalStorage({ [STORAGE_KEY]: "garbage-not-json" });
    await reset();
    expect(mod!.getWatchHistory()).toEqual([]);
  });

  it("resets to defaults on localStorage getItem throw", async () => {
    stubLocalStorage({ [STORAGE_KEY]: JSON.stringify({ version: 1, watchHistory: [], browse: {} }) });
    vi.stubGlobal("localStorage", {
      getItem: () => { throw new Error("localStorage denied"); },
      setItem: () => {},
      removeItem: () => {},
    });
    await reset();
    expect(mod!.getWatchHistory()).toEqual([]);
    expect(mod!.getBrowsePreferences().query).toBe("");
  });
});
