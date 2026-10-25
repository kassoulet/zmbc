/**
 * Admin → one video (`#/admin/video?key=`): the catalog facts, every object
 * that shares the video's stem, and the video's own trail.
 *
 * @vitest-environment jsdom
 */

import { afterEach, describe, expect, it, vi } from "vitest";

const navigate = vi.fn();
vi.mock("../src/router", () => ({ navigate: (p: string) => navigate(p) }));

const apiBase = () => "https://api.example";
vi.mock("../src/media-base", () => ({
  apiBase: () => apiBase(),
  resolveMediaUrl: (path: string) => `https://media.example${path}`,
  resolveLinkUrl: (path: string) => `https://site.example${path}`,
}));

const KEY = "lowres-stream/u/uc9b87912/3c384e-demo.zmbc";

const video = {
  object_key: KEY,
  title: "Demo",
  status: "done",
  size: 2048,
  frame_count: 1400,
  gop_count: 8,
  width: 320,
  height: 200,
  duration_ms: 20_000,
  owner_id: "uc9b87912",
  created_at: 1_792_925_218,
  moderated: false,
  visibility: "public",
};

/** What the page's two GETs see. */
const seen: string[] = [];
function stubApi(entries: unknown[] = []) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string) => {
      seen.push(String(url));
      const path = new URL(String(url)).pathname;
      if (path === "/api/admin/check") return { ok: true, json: async () => ({}) };
      if (path === "/api/admin/videos") return { ok: true, json: async () => [video] };
      if (path === "/api/admin/audit") return { ok: true, json: async () => ({ entries }) };
      return { ok: false, status: 404, json: async () => ({}) };
    }),
  );
}

vi.mock("../src/auth", () => ({
  apiFetch: (url: string, init?: RequestInit) => fetch(url, init),
  getCurrentUser: async () => ({ id: "u-admin", name: "Adm" }),
  requireAuth: async () => true,
  renderAuthButton: () => {},
}));

import { renderAdminVideo, videoSidecarKeys } from "../src/admin";

afterEach(() => {
  vi.unstubAllGlobals();
  seen.length = 0;
});

async function render(entries: unknown[] = [], key = KEY): Promise<HTMLElement> {
  stubApi(entries);
  // The view addresses a few elements by id, document-wide: one view at a time.
  document.body.innerHTML = "";
  const root = document.createElement("div");
  document.body.appendChild(root);
  renderAdminVideo(root, key);
  // The page paints from three awaited calls; wait for the body to have
  // something other than its loading placeholder before asserting.
  await vi.waitFor(() => {
    const body = root.querySelector("#admin-video-body");
    if (!body || (body.textContent ?? "").includes("Loading the video")) {
      throw new Error("still loading");
    }
  });
  return root;
}

describe("videoSidecarKeys", () => {
  it("names every object that shares the video's stem", () => {
    expect(videoSidecarKeys(KEY).map((s) => s.key)).toEqual([
      KEY,
      "lowres-stream/u/uc9b87912/3c384e-demo-thumbgrid.avif",
      "lowres-stream/u/uc9b87912/3c384e-demo.thumb.avif",
      "lowres-stream/u/uc9b87912/3c384e-demo.report.json",
      "lowres-stream/u/uc9b87912/3c384e-demo.meta.json",
    ]);
  });

  it("works for an AV1 rendition too", () => {
    expect(videoSidecarKeys("lowres-stream/u/u1/x.mkv").map((s) => s.label)).toContain("report");
  });
});

describe("admin video page", () => {
  it("shows the catalog facts and a link to every object", async () => {
    const root = await render();

    const text = root.textContent ?? "";
    expect(text).toContain("Demo");
    expect(text).toContain("320×200");
    expect(text).toContain("0:20"); // 20 000 ms, mm:ss
    expect(text).toContain("uc9b87912");

    const hrefs = [...root.querySelectorAll("a")].map((a) => a.getAttribute("href"));
    expect(hrefs).toContain(
      "https://media.example/lowres-stream/u/uc9b87912/3c384e-demo.report.json",
    );
    expect(hrefs).toContain(
      "https://media.example/lowres-stream/u/uc9b87912/3c384e-demo-thumbgrid.avif",
    );
    // The two views an admin usually wants next: in-app routes carrying the
    // absolute media URL the player expects.
    const watchUrl = `/watch?url=${encodeURIComponent(
      "https://site.example/lowres-stream/u/uc9b87912/3c384e-demo.zmbc",
    )}`;
    expect(hrefs).toContain(watchUrl);
    expect(hrefs).toContain(
      `/studio?url=${encodeURIComponent("https://site.example/lowres-stream/u/uc9b87912/3c384e-demo.zmbc")}`,
    );

    // The trail is asked for this video only.
    expect(seen.some((u) => u.includes("/api/admin/audit?key="))).toBe(true);
  });

  it("lists the video's own changes", async () => {
    const root = await render([
      {
        id: 1,
        created_at: 1_792_925_218,
        action: "video.update",
        actor_id: "uc9b87912",
        actor_name: "dev",
        object_key: KEY,
        subject_id: null,
        detail: { changes: { title: { from: "Old", to: "Demo" } } },
      },
    ]);

    const text = root.textContent ?? "";
    expect(text).toContain("Edited metadata");
    expect(text).toContain("title: Old → Demo");
    expect(text).toContain("dev");
  });

  it("says so when the video has no trail yet", async () => {
    const root = await render([]);
    expect(root.textContent).toContain("No changes recorded for this video yet.");
  });

  it("refuses a key that is not in the catalog", async () => {
    const root = await render([], "lowres-stream/u/u1/missing.zmbc");
    expect(root.textContent).toContain("Not in the catalog");
  });

  it("says when no key was given at all", async () => {
    const root = await render([], "");
    expect(root.textContent).toContain("No video key given.");
  });
});
