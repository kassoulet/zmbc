/**
 * Lint-style convention test: every routed view in `zmbc-web-platform/src`
 * must register a `__<view>Cleanup` on its root container, and `main.ts`
 * must invoke it on route change (see `docs/KANBAN.md` → "Frontend
 * conventions — view teardown").
 *
 * This is a static source scan (no DOM / WASM): it reads the view sources
 * and asserts the teardown convention, so a new routed view that skips
 * cleanup fails here automatically.
 *
 * @vitest-environment node
 */

import { describe, it, expect } from "vitest";
import { readFileSync, existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const SRC_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../src");
const MAIN_FILE = path.join(SRC_DIR, "main.ts");

/** Derive the routed views from main.ts's route handler: `render<View>(root…`.
 *  Only names with a matching module file count — inline render helpers that
 *  take the root container (e.g. `renderFeatureDisabled` for feature-gated
 *  routes) are NOT routed views and must not appear here. */
function routedViews(): string[] {
  const mainSrc = readFileSync(MAIN_FILE, "utf-8");
  const views = new Set<string>();
  for (const m of mainSrc.matchAll(/render([A-Z][A-Za-z0-9]*)\(\s*root/g)) {
    views.add(m[1]);
  }
  return [...views]
    .filter((view) => existsSync(path.join(SRC_DIR, `${cleanupKey(view)}.ts`)))
    .sort();
}

/** "Browse" → "browse" — every current view is a single lowercase word, so the
 *  module file name and the `__*Cleanup` key both derive from this. */
function cleanupKey(viewName: string): string {
  return viewName[0].toLowerCase() + viewName.slice(1);
}

describe("view-teardown convention (lint)", () => {
  const views = routedViews();
  const mainSrc = readFileSync(MAIN_FILE, "utf-8");

  it("discovers exactly the routed views from main.ts", () => {
    // NOTE: this expected list is the one hardcoded part of the lint. When a
    // new routed view is added to main.ts, update this list in lockstep — the
    // per-view tests below then enforce its __<view>Cleanup automatically.
    expect(views).toEqual([
      "About",
      "Admin",
      "Browse",
      "Encode",
      "Landing",
      "Stress",
      "Studio",
      "Upload",
      "Watch",
    ]);
  });

  for (const view of views) {
    const key = cleanupKey(view);
    const file = path.join(SRC_DIR, `${key}.ts`);

    it(`${key}.ts exists`, () => {
      // View names are single lowercase words (browse.ts, watch.ts, …), so
      // the module file name and __*Cleanup key derive from the same
      // lowercase form; a multi-word view would fail loudly here.
      expect(existsSync(file), `missing view module ${file}`).toBe(true);
    });

    it(`${key}.ts registers __${key}Cleanup on its container`, () => {
      const src = readFileSync(file, "utf-8");
      // The assignment itself: `(container as any).__<key>Cleanup = …`
      expect(src, `${key}.ts must assign __${key}Cleanup`).toMatch(
        new RegExp(`__${key}Cleanup\\s*=`),
      );
      // And it must be assigned onto the container element, not left dangling.
      expect(src, `__${key}Cleanup must be assigned onto the container element`).toMatch(
        new RegExp(`container[\\s\\S]{0,60}__${key}Cleanup\\s*=`),
      );
    });

    it(`main.ts invokes __${key}Cleanup on route change`, () => {
      expect(
        mainSrc,
        `main.ts must call (root as any).__${key}Cleanup() in the route handler`,
      ).toMatch(new RegExp(`\\(root as any\\)\\.__${key}Cleanup\\(\\)`));
    });
  }

  it("every __*Cleanup registered in a view is invoked by main.ts (no orphans)", () => {
    const registered = new Set<string>();
    for (const view of views) {
      const src = readFileSync(path.join(SRC_DIR, `${cleanupKey(view)}.ts`), "utf-8");
      for (const m of src.matchAll(/__([a-zA-Z]+Cleanup)\s*=/g)) registered.add(m[1]);
    }

    const invoked = new Set<string>();
    for (const m of mainSrc.matchAll(/__([a-zA-Z]+Cleanup)/g)) invoked.add(m[1]);

    for (const key of registered) {
      expect(invoked.has(key), `main.ts never invokes __${key} (registered in a view)`).toBe(true);
    }
  });
});
