/**
 * Admin → one video (`/admin-video?key=`): the catalog facts, every object
 * that shares the video's stem, and the video's own trail.
 *
 * @vitest-environment jsdom
 */

import { afterEach, describe, expect, it, vi } from "vitest";

const navigate = vi.fn();
// `routeHref` is part of the module's surface the admin view uses for links;
// a mock that only has `navigate` makes every href throw inside the template.
vi.mock("../src/router", () => ({
  navigate: (p: string) => navigate(p),
  routeHref: (p: string) => p,
}));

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

/** What the page's GETs see. */
const seen: string[] = [];
/** Keys the page asked the API to delete. */
const deleted: string[] = [];
/** The media bucket's answer for the report: 404 by default is overridden
 *  per test, like an older upload that predates the report. */
let reportStatus = 200;
let reportBody: unknown = null;
function stubApi(entries: unknown[] = []) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      seen.push(String(url));
      const parsed = new URL(String(url));
      const path = parsed.pathname;
      if (init?.method === "DELETE" && path.startsWith("/api/admin/videos/")) {
        deleted.push(decodeURIComponent(path.slice("/api/admin/videos/".length)));
        return { ok: true, status: 200, json: async () => ({ ok: true }) };
      }
      // The encoding report is served from the media bucket, not the API.
      if (parsed.host === "media.example") {
        if (reportStatus !== 200) return { ok: false, status: reportStatus, json: async () => ({}) };
        return { ok: true, status: 200, json: async () => (reportBody ?? report) };
      }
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

import {
  encodingReportHtml,
  encodingSettingsRows,
  encodingSourceRows,
  gopTableHtml,
  renderAdminVideo,
  videoSidecarKeys,
} from "../src/admin";
import type { EncodingReport } from "../src/encoding-report";

const report: EncodingReport = {
  schema: "zmbc-encoding-report/1",
  generated_at: "2026-10-25T12:00:00.000Z",
  source: {
    kind: "avi",
    container: "AVI (ZMBV capture)",
    files: [{ name: "demo.avi", size_bytes: 40_000_000 }],
    size_bytes: 40_000_000,
    video_codec: "zmbv",
    audio_codec: "pcm_s16le",
    width: 320,
    height: 200,
    pixel_format: null,
    framerate: "70/1",
    framerate_value: 70,
    frame_count: 1400,
    duration_ms: 20_000,
    bitrate_kbps: 16_000,
  },
  encoding: {
    path: "lossless-zmbc",
    video: {
      codec: "zmbv",
      compression: "Zstd",
      compression_level: 19,
      gop_size: 255,
      quantizer: null,
      keyframe_interval_secs: null,
      bitrate_kbps: null,
      max_bitrate_kbps: null,
      encoder: "browser (zmbc-encoder wasm)",
      chroma: null,
      bit_depth: null,
      speed: null,
    },
    audio: {
      codec: "FLAC",
      compression_level: 5,
      bitrate_kbps: null,
      channels: 2,
      sample_rate_hz: 44_100,
    },
    elapsed_ms: 8_000,
  },
  output: {
    name: "demo.zmbc",
    media_type: "zmbc",
    container: "Zmbc/1",
    size_bytes: 10_000,
    duration_ms: 20_000,
    bitrate_kbps: 4,
    gop_count: 6,
  },
  gops: Array.from({ length: 6 }, (_, i) => ({
    index: i,
    offset_bytes: i * 1000,
    bytes: 1000,
    frames: 233,
    duration_ms: 3333.3,
    bitrate_kbps: 2.4,
    share_pct: 10,
    width: 320,
    height: 200,
    pixel_format: "RGB565",
    keyframe: true,
  })),
  gop_summary: {
    count: 6,
    total_bytes: 6000,
    mean_bytes: 1000,
    min_bytes: 1000,
    max_bytes: 1000,
    mean_frames: 233,
    mean_bitrate_kbps: 2.4,
  },
};

afterEach(() => {
  vi.unstubAllGlobals();
  seen.length = 0;
  deleted.length = 0;
  navigate.mockClear();
});

async function render(
  entries: unknown[] = [],
  key = KEY,
  report_?: { status: number; body?: unknown },
): Promise<HTMLElement> {
  reportStatus = report_?.status ?? 200;
  reportBody = report_?.body ?? null;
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

  it("deletes the video and goes back to the panel", async () => {
    vi.stubGlobal("confirm", () => true);
    const root = await render();
    (root.querySelector("#admin-video-delete") as HTMLButtonElement).click();

    await vi.waitFor(() => expect(navigate).toHaveBeenCalledWith("/admin"));
    expect(deleted).toEqual([KEY]);
  });

  it("renders the encoding report inline: codecs, settings and the GOP table", async () => {
    const root = await render();
    const el = root.querySelector("#admin-video-report") as HTMLElement;
    await vi.waitFor(() => {
      if (!el.querySelector(".admin-gop-table")) throw new Error("report not rendered yet");
    });

    const text = el.textContent ?? "";
    expect(text).toContain("AVI (ZMBV capture)");
    expect(text).toContain("Zstd");
    expect(text).toContain("19"); // zstd level
    expect(text).toContain("FLAC");
    expect(text).toContain("browser (zmbc-encoder wasm)");
    expect(text).toContain("Zmbc/1");
    expect(text).toContain("6 GOP(s)");

    // One row per GOP, with its offset, size, frames and share.
    const rows = el.querySelectorAll(".admin-gop-table tbody tr");
    expect(rows).toHaveLength(6);
    expect(rows[1].textContent).toContain("1,000"); // offset of GOP 1
    expect(el.textContent).toContain("10%");
  });

  it("says so when the video has no report (an older upload, a dropped-in file)", async () => {
    const root = await render([], KEY, { status: 404 });
    const el = root.querySelector("#admin-video-report") as HTMLElement;
    await vi.waitFor(() => {
      if (!el.textContent?.includes("No encoding report")) throw new Error("still loading");
    });
    expect(el.textContent).toContain("No encoding report for this video.");
  });
});

describe("encoding report rendering", () => {
  it("lists the source facts and the encoding settings", () => {
    expect(encodingSourceRows(report)).toContainEqual(["Source", "demo.avi"]);
    expect(encodingSourceRows(report)).toContainEqual(["Resolution", "320×200"]);
    expect(encodingSourceRows(report)).toContainEqual(["Frame rate", "70/1 (70.00 Hz)"]);
    expect(encodingSourceRows(report)).toContainEqual(["Duration", "0:20"]);

    const settings = encodingSettingsRows(report);
    expect(settings).toContainEqual(["Path", "lossless-zmbc"]);
    expect(settings).toContainEqual(["Compression", "Zstd"]);
    expect(settings).toContainEqual(["Level", "19"]);
    expect(settings).toContainEqual(["GOP size", "255"]);
    expect(settings).toContainEqual(["Audio bitrate", "—"]);
    expect(settings).toContainEqual(["Sample rate", "44100 Hz"]);
    expect(settings).toContainEqual(["Encode time", "8.0 s"]);
  });

  it("shows the AV1 bit depth, rav1e speed and rate-control targets", () => {
    const av1: EncodingReport = {
      ...report,
      encoding: {
        ...report.encoding,
        video: {
          ...report.encoding.video,
          bit_depth: 10,
          speed: 6,
          bitrate_kbps: 2000,
          max_bitrate_kbps: 4000,
        },
      },
    };
    const settings = encodingSettingsRows(av1);
    expect(settings).toContainEqual(["Bit depth", "10-bit"]);
    expect(settings).toContainEqual(["Speed", "6"]);
    expect(settings).toContainEqual(["Target bitrate", "2,000 kbps"]);
    expect(settings).toContainEqual(["Max bitrate", "4,000 kbps"]);
  });

  it("caps a long GOP table and says what it showed", () => {
    const many = Array.from({ length: 250 }, (_, i) => ({ ...report.gops[0], index: i }));
    const html = gopTableHtml(many, 200);
    expect(html).toContain("Showing the first 200 of 250 GOPs.");
    expect((html.match(/<tr>/g) ?? []).length).toBeGreaterThan(200);
  });

  it("does not invent GOPs a report of an unanalysed file has none of", () => {
    expect(gopTableHtml([])).toContain("no per-GOP detail");
  });

  it("escapes what the report says", () => {
    const html = encodingReportHtml({
      ...report,
      source: { ...report.source, files: [{ name: "<img src=x>", size_bytes: 1 }] },
    });
    expect(html).toContain("&lt;img src=x&gt;");
    expect(html).not.toContain("<img src=x>");
  });
});
