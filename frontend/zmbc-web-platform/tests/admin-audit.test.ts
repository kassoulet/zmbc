/**
 * Admin activity tab: the trail's formatting helpers.
 *
 * @vitest-environment jsdom
 */

import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("../src/router", () => ({ navigate: vi.fn(), routeHref: (p: string) => p }));
vi.mock("../src/media-base", () => ({ apiBase: () => "https://api.example" }));

import {
  auditActionLabel,
  auditActionOptions,
  auditActor,
  auditTableHtml,
  describeAuditDetail,
  filterAuditEntries,
  loadAudit,
} from "../src/admin";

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

  it("offers one action option per action in the trail, and filters on it", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => ({
        ok: true,
        json: async () => ({
          entries: [
            entry({ id: 1, action: "video.update" }),
            entry({ id: 2, action: "video.delete", object_key: "lowres-stream/u/uc9b87912/zzz-demo.zmbc" }),
            entry({ id: 3, action: "video.update", object_key: "lowres-stream/u/uc9b87912/aaa-demo.zmbc" }),
          ],
        }),
      })),
    );
    const container = document.createElement("div");
    container.innerHTML = '<div id="audit-table-container"></div>';
    await loadAudit(container);

    const options = [...container.querySelectorAll(".admin-filter-action option")].map((o) =>
      (o as HTMLOptionElement).value,
    );
    expect(options).toEqual(["", "video.delete", "video.update"]);

    const select = container.querySelector(".admin-filter-action") as HTMLSelectElement;
    select.value = "video.delete";
    select.dispatchEvent(new Event("change"));
    expect(container.querySelectorAll(".admin-audit-rows tbody tr")).toHaveLength(1);
    expect(container.querySelector(".admin-filter-count").textContent).toBe("1 of 3 entries");

    // "zzz-demo" is the deleted video: the key filter narrows it further.
    const input = container.querySelector(".admin-filter-key") as HTMLInputElement;
    input.value = "AAA-DEMO";
    input.dispatchEvent(new Event("input"));
    expect(container.querySelector(".admin-audit-rows").textContent).toContain(
      "No changes match this filter.",
    );

    select.value = "";
    select.dispatchEvent(new Event("change"));
    expect(container.querySelectorAll(".admin-audit-rows tbody tr")).toHaveLength(1);
    expect(container.querySelector(".admin-audit-rows").textContent).toContain("aaa-demo.zmbc");
  });
});

describe("filterAuditEntries", () => {
  const entries = [
    entry({ id: 1, action: "video.update", object_key: "lowres-stream/u/u1/demo.zmbc" }),
    entry({ id: 2, action: "account.register", object_key: null }),
    entry({ id: 3, action: "video.update", object_key: "lowres-stream/u/u2/OTHER.mkv" }),
  ];

  it("returns everything for an empty filter", () => {
    expect(filterAuditEntries(entries, {})).toHaveLength(3);
    expect(filterAuditEntries(entries, { action: "", key: "  " })).toHaveLength(3);
  });

  it("matches the action exactly", () => {
    expect(filterAuditEntries(entries, { action: "video.update" }).map((e) => e.id)).toEqual([1, 3]);
    expect(filterAuditEntries(entries, { action: "video.up" })).toEqual([]);
  });

  it("matches a case-insensitive key substring, and skips entries without one", () => {
    expect(filterAuditEntries(entries, { key: "other" }).map((e) => e.id)).toEqual([3]);
    expect(filterAuditEntries(entries, { key: "/u/u1/" }).map((e) => e.id)).toEqual([1]);
  });

  it("applies both filters together", () => {
    expect(filterAuditEntries(entries, { action: "video.update", key: "other" }).map((e) => e.id)).toEqual([3]);
    expect(filterAuditEntries(entries, { action: "account.register", key: "demo" })).toEqual([]);
  });
});

describe("auditActionOptions", () => {
  it("lists the actions present, labelled and sorted by label", () => {
    expect(
      auditActionOptions([
        entry({ action: "video.update" }),
        entry({ action: "video.future_thing" }),
        entry({ action: "video.upload" }),
      ]),
    ).toEqual([
      { value: "video.update", label: "Edited metadata" },
      { value: "video.upload", label: "Uploaded" },
      { value: "video.future_thing", label: "video.future_thing" },
    ]);
  });
});

describe("auditTableHtml", () => {
  it("says the filter matched nothing rather than that the trail is empty", () => {
    expect(auditTableHtml([])).toContain("No changes match this filter.");
  });
});
