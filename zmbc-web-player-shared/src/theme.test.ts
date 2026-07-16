/**
 * Unit tests for the shared theme module.
 *
 * Covers the four behaviours that, if broken, would silently degrade the
 * UX for every user on every page-load:
 *
 *   1. resolveInitialTheme priority (stored > system > fallback).
 *   2. setTheme persistence to localStorage.
 *   3. toggleTheme round-trip (Light \u2192 Dark \u2192 Light returns to start).
 *   4. getThemeIcon target-state convention.
 *
 * Test environment note: vitest runs with jsdom/happy-dom which provides
 * a real `document` global. We can't replace it via `vi.stubGlobal`; we
 * spy on `document.documentElement.getAttribute`/`setAttribute` instead.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  getCurrentTheme,
  getStoredTheme,
  getSystemPreference,
  getThemeIcon,
  onThemeChange,
  resolveInitialTheme,
  setTheme,
  toggleTheme,
  type Theme,
} from "./theme";

const STORAGE_KEY = "zmbc-theme";
const ATTR = "data-theme";

/** Per-test environment. `initialAttr` controls what getAttribute returns;
 *  if null, getAttribute returns null (attribute unset). `prefersDark`
 *  controls the matchMedia fallback. `stored` seeds localStorage. */
function stubEnv(opts: {
  stored?: Theme | null;
  prefersDark?: boolean;
  initialAttr?: Theme | null;
}): void {
  const stored = opts.stored === undefined ? null : opts.stored;
  const prefersDark = opts.prefersDark ?? false;
  const initialAttr = opts.initialAttr === undefined ? null : opts.initialAttr;

  const lsStore: Record<string, string> = {};
  if (stored !== null) lsStore[STORAGE_KEY] = stored;
  vi.stubGlobal("localStorage", {
    getItem: (k: string) => (k in lsStore ? lsStore[k] : null),
    setItem: (k: string, v: string) => { lsStore[k] = String(v); },
    removeItem: (k: string) => { delete lsStore[k]; },
  });

  vi.stubGlobal("matchMedia", (q: string) => ({
    matches: q.includes("dark") ? prefersDark : !prefersDark,
    media: q,
    addEventListener: () => {},
    removeEventListener: () => {},
    addListener: () => {},
    removeListener: () => {},
    dispatchEvent: () => false,
    onchange: null,
  }));

  // Spy on the real documentElement's getAttribute/setAttribute. We don't
  // stub the whole `document` global because jsdom refuses that.
  vi.spyOn(document.documentElement, "getAttribute").mockImplementation(
    ((k: string) => (k === ATTR ? initialAttr : null)) as typeof Document.prototype.getAttribute,
  );
  vi.spyOn(document.documentElement, "setAttribute").mockImplementation(
    ((k: string, v: string) => {
      // Capture the most recently set value so subsequent getAttribute calls return it.
      if (k === ATTR) (document.documentElement as any).__lastSetAttr = v;
    }) as typeof Document.prototype.setAttribute,
  );
  // Update getAttribute to consult the captured value when initialAttr was null.
  vi.spyOn(document.documentElement, "getAttribute").mockImplementation(
    ((k: string) => {
      if (k !== ATTR) return null;
      if (initialAttr !== null) return initialAttr;
      return (document.documentElement as any).__lastSetAttr ?? null;
    }) as typeof Document.prototype.getAttribute,
  );
}

beforeEach(() => {
  (document.documentElement as any).__lastSetAttr = undefined;
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  (document.documentElement as any).__lastSetAttr = undefined;
  document.documentElement.removeAttribute(ATTR);
});

describe("resolveInitialTheme", () => {
  it("returns the stored theme when localStorage has a valid value", () => {
    stubEnv({ stored: "light", prefersDark: true });
    expect(resolveInitialTheme()).toBe("light");
    stubEnv({ stored: "dark", prefersDark: false });
    expect(resolveInitialTheme()).toBe("dark");
  });

  it("falls back to the system preference when localStorage is empty", () => {
    stubEnv({ stored: null, prefersDark: true });
    expect(resolveInitialTheme()).toBe("dark");
    stubEnv({ stored: null, prefersDark: false });
    expect(resolveInitialTheme()).toBe("light");
  });

  it("ignores invalid stored values (treated as no storage)", () => {
    stubEnv({ prefersDark: false });
    vi.stubGlobal("localStorage", {
      getItem: () => "purple",
      setItem: () => {},
      removeItem: () => {},
    });
    expect(resolveInitialTheme()).toBe("light");
  });
});

describe("setTheme + getStoredTheme", () => {
  it("persists the theme to localStorage and applyTheme sets the attribute", () => {
    stubEnv({});
    setTheme("light");
    expect(getStoredTheme()).toBe("light");
    expect(document.documentElement.getAttribute(ATTR)).toBe("light");
    setTheme("dark");
    expect(getStoredTheme()).toBe("dark");
    expect(document.documentElement.getAttribute(ATTR)).toBe("dark");
  });

  it("getCurrentTheme returns resolveInitialTheme when the attribute is unset", () => {
    stubEnv({ initialAttr: null, prefersDark: true });
    expect(getCurrentTheme()).toBe("dark");
    stubEnv({ initialAttr: null, prefersDark: false });
    expect(getCurrentTheme()).toBe("light");
  });

  it("getCurrentTheme honours the attribute when set", () => {
    stubEnv({ initialAttr: "light", prefersDark: true });
    // system prefers dark, but attribute overrides \u2014 returns "light".
    expect(getCurrentTheme()).toBe("light");
  });
});

describe("toggleTheme", () => {
  it("flips light \u2192 dark and back to light (round-trip)", () => {
    stubEnv({ initialAttr: "light" });
    expect(toggleTheme()).toBe("dark");
    expect(getCurrentTheme()).toBe("dark");
    expect(toggleTheme()).toBe("light");
    expect(getCurrentTheme()).toBe("light");
  });

  it("flips dark \u2192 light (starting from dark attribute)", () => {
    stubEnv({ initialAttr: "dark", prefersDark: true });
    expect(toggleTheme()).toBe("light");
    expect(getStoredTheme()).toBe("light");
  });
});

describe("getSystemPreference", () => {
  it("returns dark when matchMedia matches prefers-color-scheme: dark", () => {
    stubEnv({ prefersDark: true });
    expect(getSystemPreference()).toBe("dark");
  });
  it("returns light when matchMedia does NOT match", () => {
    stubEnv({ prefersDark: false });
    expect(getSystemPreference()).toBe("light");
  });
});

describe("getThemeIcon", () => {
  it("returns the sun glyph when in dark mode (target = light)", () => {
    expect(getThemeIcon("dark")).toBe("\u2600");
  });
  it("returns the moon glyph when in light mode (target = dark)", () => {
    expect(getThemeIcon("light")).toBe("\U0001F319");
  });
});

describe("onThemeChange", () => {
  it("fires the subscribed callback when toggleTheme runs", () => {
    stubEnv({ initialAttr: "dark" });
    const calls: Theme[] = [];
    onThemeChange((t) => calls.push(t));
    toggleTheme();
    expect(calls).toEqual(["light"]);
    toggleTheme();
    expect(calls).toEqual(["light", "dark"]);
  });

  it("the returned unsubscribe function prevents further callbacks", () => {
    stubEnv({ initialAttr: "dark" });
    const calls: Theme[] = [];
    const unsub = onThemeChange((t) => calls.push(t));
    toggleTheme();
    expect(calls).toEqual(["light"]);
    unsub();
    toggleTheme();
    expect(calls).toEqual(["light"]);  // second toggle was not observed
  });

  it("multiple subscribers all fire in subscribe order", () => {
    stubEnv({ initialAttr: "dark" });
    const order: string[] = [];
    onThemeChange(() => order.push("first"));
    onThemeChange(() => order.push("second"));
    onThemeChange(() => order.push("third"));
    toggleTheme();
    expect(order).toEqual(["first", "second", "third"]);
  });
});
