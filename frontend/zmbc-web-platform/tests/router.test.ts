/**
 * `beginNavigation()` — the navigation token main.ts checks after each lazy
 * route-chunk await, so a slow superseded navigation never renders over the
 * current view.
 *
 * @vitest-environment jsdom
 */

import { describe, it, expect } from "vitest";
import { beginNavigation } from "../src/router";

describe("beginNavigation", () => {
  it("a slow chunk from a superseded navigation does not render", async () => {
    const rendered: string[] = [];
    let resolveSlow!: () => void;
    const slowChunk = new Promise<void>((r) => (resolveSlow = r));

    // Same shape as main.ts's route handler: token first, check after await.
    const navigate = async (view: string, chunk: Promise<void>) => {
      const isCurrent = beginNavigation();
      await chunk;
      if (isCurrent()) rendered.push(view);
    };

    const first = navigate("encode", slowChunk); // chunk still loading…
    const second = navigate("about", Promise.resolve()); // …user moves on
    await second;
    resolveSlow();
    await first;

    expect(rendered).toEqual(["about"]);
  });

  it("the latest navigation stays current", () => {
    const a = beginNavigation();
    expect(a()).toBe(true);
    const b = beginNavigation();
    expect(a()).toBe(false);
    expect(b()).toBe(true);
  });
});
