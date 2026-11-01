// @vitest-environment jsdom
//
// A deployment served from a subpath (`ZMBC_BASE=/zmbc/`) gets URLs like
// `/zmbc/admin-video`: the router has to strip that prefix before matching a
// route and put it back on every link and pushState. Without it, every route
// falls through to the default view — which is how the landing build behaved
// for anything but `/`.

import { afterEach, describe, expect, it } from "vitest";
import { routeBase, routeHref, routePath } from "../src/router";

afterEach(() => {
  delete (window as any).ZMBC_BASE;
});

describe("router mount path", () => {
  it("is the domain root when nothing says otherwise", () => {
    expect(routeBase()).toBe("");
    expect(routePath("/admin-video")).toBe("/admin-video");
    expect(routeHref("/admin")).toBe("/admin");
  });

  it("strips a subpath prefix so the route table still matches", () => {
    (window as any).ZMBC_BASE = "/zmbc/";
    expect(routeBase()).toBe("/zmbc");
    expect(routePath("/zmbc/admin-video")).toBe("/admin-video");
    expect(routePath("/zmbc/watch")).toBe("/watch");
    // The mount point itself is the default route.
    expect(routePath("/zmbc")).toBe("/");
    expect(routePath("/zmbc/")).toBe("/");
  });

  it("puts the prefix back on links and history entries", () => {
    (window as any).ZMBC_BASE = "/zmbc/";
    expect(routeHref("/admin-video?key=lowres-stream%2Fu%2Fx.mkv")).toBe(
      "/zmbc/admin-video?key=lowres-stream%2Fu%2Fx.mkv",
    );
    expect(routeHref("/")).toBe("/zmbc/");
  });

  it("leaves a path that only looks prefixed alone", () => {
    (window as any).ZMBC_BASE = "/zmbc";
    expect(routePath("/zmbctx/admin")).toBe("/zmbctx/admin");
  });
});
