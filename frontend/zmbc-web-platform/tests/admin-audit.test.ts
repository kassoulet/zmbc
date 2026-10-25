/**
 * Admin activity tab: the trail's formatting helpers.
 *
 * @vitest-environment jsdom
 */

import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("../src/router", () => ({ navigate: vi.fn() }));
vi.mock("../src/media-base", () => ({ apiBase: () => "https://api.example" }));

import { auditActionLabel, auditActor, describeAuditDetail, loadAudit } from "../src/admin";

afterEach(() => vi.unstubAllGlobals());

const entry = (over: Record<string, unknown> = {}) => ({
  id: 1,
  created_at: 1_792_925_218,
  action: "video.update",
  actor_id: "uc9b87912",
  actor_name: "dev",
  object_key: "lowres-stream/u/uc9b87912/3c384e-demo.zmbc",
  subject_id: null,
  detail: null,
  ...over,
});

describe("describeAuditDetail", () => {
  it("renders a metadata edit as field old → new lines", () => {
    expect(
      describeAuditDetail(
        entry({
          detail: {
            changes: {
              title: { from: "Old", to: "New" },
              visibility: { from: "public", to: "private" },
              groups: { from: null, to: '["TRSI"]' },
            },
          },
        }),
      ),
    ).toEqual([
      "title: Old → New",
      "visibility: public → private",
      'groups: — → ["TRSI"]',
    ]);
  });

  it("summarises a delete by what went to the trash", () => {
    expect(
      describeAuditDetail(
        entry({
          action: "video.delete",
          detail: { trashed: ["a.zmbc", "a-thumbgrid.avif", "a.report.json"] },
        }),
      ),
    ).toEqual(["3 object(s) moved to trash"]);
  });

  it("describes uploads, recompression and flag changes", () => {
    expect(
      describeAuditDetail(entry({ action: "video.upload", detail: { media_type: "zmbc", size: 2048 } })),
    ).toEqual(["media zmbc · 2.0 KB"]);
    expect(
      describeAuditDetail(entry({ detail: { from_bytes: 5 * 1024 * 1024, to_bytes: 1024 * 1024 } })),
    ).toEqual(["5.0 MB → 1.0 MB"]);
    expect(describeAuditDetail(entry({ detail: { admin: true } }))).toEqual(["admin → yes"]);
    expect(describeAuditDetail(entry({ detail: { updated: 12 } }))).toEqual(["12 video(s) backfilled"]);
  });

  it("falls back to the raw detail for an action it has not been taught", () => {
    expect(describeAuditDetail(entry({ detail: { something_new: 1 } }))).toEqual(['{"something_new":1}']);
  });

  it("has nothing to say without a detail", () => {
    expect(describeAuditDetail(entry())).toEqual([]);
    expect(describeAuditDetail(entry({ detail: "text" }))).toEqual([]);
  });

  it("clips long values instead of blowing up the row", () => {
    const long = "x".repeat(200);
    const [line] = describeAuditDetail(
      entry({ detail: { changes: { description: { from: null, to: long } } } }),
    );
    expect(line.endsWith("…")).toBe(true);
    expect(line.length).toBeLessThan(100);
  });
});

describe("auditActor", () => {
  it("prefers the display name, then the id, then 'system'", () => {
    expect(auditActor(entry())).toBe("dev");
    expect(auditActor(entry({ actor_name: null }))).toBe("uc9b87912");
    expect(auditActor(entry({ actor_name: null, actor_id: null }))).toBe("system");
  });
});

describe("auditActionLabel", () => {
  it("names the known actions and passes unknown ones through", () => {
    expect(auditActionLabel("video.visibility")).toBe("Set visibility");
    expect(auditActionLabel("account.register")).toBe("Registered");
    expect(auditActionLabel("video.future_thing")).toBe("video.future_thing");
  });
});

/** The Activity tab itself: `loadAudit` fills a container from the API. */
async function renderTab(entries: unknown[]): Promise<string> {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => ({ ok: true, json: async () => ({ entries }) })),
  );
  const container = document.createElement("div");
  container.innerHTML = '<div id="audit-table-container"></div>';
  await loadAudit(container);
  return container.textContent ?? "";
}

describe("admin activity tab", () => {
  it("renders who changed what, with the changed fields", async () => {
    const text = await renderTab([
      entry({
        detail: { changes: { title: { from: "Old name", to: "New name" } } },
      }),
      entry({ id: 2, action: "video.delete", detail: { trashed: ["a.zmbc"] } }),
    ]);
    expect(text).toContain("Edited metadata");
    expect(text).toContain("title: Old name → New name");
    expect(text).toContain("lowres-stream/u/uc9b87912/3c384e-demo.zmbc");
    expect(text).toContain("Deleted");
    expect(text).toContain("1 object(s) moved to trash");
    expect(text).toContain("dev");
  });

  it("says so when nothing has been recorded", async () => {
    expect(await renderTab([])).toContain("No changes recorded yet.");
  });

  it("escapes what the API sent instead of trusting it", async () => {
    const text = await renderTab([
      entry({ actor_name: '<img src=x onerror=alert(1)>', detail: null }),
    ]);
    expect(text).toContain("<img src=x onerror=alert(1)>"); // textContent, not markup
  });
});
