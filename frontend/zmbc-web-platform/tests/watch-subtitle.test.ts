/**
 * Unit tests for the watch page header subtitle cluster — the uploader /
 * uploader attribution plus the metadata parts (groups, platforms, type,
 * release context) joined into the `· a · b · c` line.
 *
 * @vitest-environment jsdom
 */

import { describe, it, expect } from "vitest";
import { buildWatchSubtitleParts, buildWatchSubtitleTags, formatTimecode } from "../src/watch";

describe("formatTimecode (M:SS at the header framerate)", () => {
  const header = { framerate_num: 25, framerate_den: 1 } as const;

  it("formats frames as M:SS", () => {
    expect(formatTimecode(0, header)).toBe("0:00");
    expect(formatTimecode(25, header)).toBe("0:01");
    expect(formatTimecode(25 * 60, header)).toBe("1:00");
    expect(formatTimecode(25 * 60 * 12 + 25 * 7, header)).toBe("12:07");
  });

  it("respects fractional framerates (70.17 fps fixture)", () => {
    // framerate_num/den = 4210/60 ≈ 70.17 fps: frame 2860 ≈ 40.76 s.
    const h = { framerate_num: 4210, framerate_den: 60 } as const;
    expect(formatTimecode(0, h)).toBe("0:00");
    expect(formatTimecode(2860, h)).toBe("0:40");
  });

  it("zero-pads the seconds and rolls over at 60 s", () => {
    // 1 fps makes the frame ↔ second mapping trivial.
    const h = { framerate_num: 1, framerate_den: 1 } as const;
    expect(formatTimecode(0, h)).toBe("0:00");
    expect(formatTimecode(7, h)).toBe("0:07");
    expect(formatTimecode(59, h)).toBe("0:59");
    expect(formatTimecode(60, h)).toBe("1:00");
  });
});

describe("buildWatchSubtitleParts", () => {
  it("trails the cluster with the labelled uploader name", () => {
    const parts = buildWatchSubtitleParts({
      uploader: "Editor User",
      group: "Fairlight",
      platform: "MS-DOS",
    });
    expect(parts[parts.length - 1]).toBe("uploaded by Editor User");
    expect(parts).toEqual(["Fairlight", "MS-DOS", "uploaded by Editor User"]);
  });

  it("omits the uploader part when no uploader is present", () => {
    const parts = buildWatchSubtitleParts({ group: "Fairlight" });
    expect(parts).toEqual(["Fairlight"]);
  });

  it("ignores empty or non-string uploader values", () => {
    expect(buildWatchSubtitleParts({ uploader: "  " })).toEqual([]);
    expect(buildWatchSubtitleParts({ uploader: 42 })).toEqual([]);
  });

  it("builds the full cluster in order: groups · platforms · type · party · year · rank · uploader (one string per item)", () => {
    const parts = buildWatchSubtitleParts({
      uploader: "Admin User",
      groups: ["Fairlight", "TRSI"],
      platforms: ["MS-DOS", "Amiga"],
      type: "demo",
      releaseParty: "The Gathering",
      releaseDate: "1997-03-15",
      ranked: 3,
    });
    expect(parts).toEqual([
      "Fairlight",
      "TRSI",
      "MS-DOS",
      "Amiga",
      "demo",
      "The Gathering",
      "1997",
      "rank #3",
      "uploaded by Admin User",
    ]);
  });

  it("keeps legacy single group/platform fallbacks working", () => {
    const parts = buildWatchSubtitleParts({
      uploader: "Editor User",
      group: "Solo",
      platform: "C64",
    });
    expect(parts).toEqual(["Solo", "C64", "uploaded by Editor User"]);
  });

  it("shows the compo status instead of a rank for a disqualified prod", () => {
    // pouët code 97: the API-driven metadata carries rankStatus (never
    // "rank #97" — that would read as a 97th-place finish).
    const parts = buildWatchSubtitleParts({
      groups: ["Halcyon", "Da Jormas"],
      platforms: ["MS-Dos"],
      type: "demo",
      releaseParty: "Assembly",
      releaseDate: "1997-08-15",
      rankStatus: "disqualified",
    });
    expect(parts).toEqual([
      "Halcyon",
      "Da Jormas",
      "MS-Dos",
      "demo",
      "Assembly",
      "1997",
      "disqualified",
    ]);
  });

  it("prefers rankStatus over a stale numeric rank", () => {
    const parts = buildWatchSubtitleParts({
      group: "Halcyon",
      ranked: 97,
      rankStatus: "disqualified",
    });
    expect(parts).toEqual(["Halcyon", "disqualified"]);
  });

  it("decodes legacy pouët rank codes stored in `ranked` (97/98/99)", () => {
    // Sidecars written before rankStatus existed stored the pouët result
    // code in `ranked` — real pouët ranks stop at 96, so 97+ is a status.
    expect(buildWatchSubtitleParts({ group: "Halcyon", ranked: 97 })).toEqual([
      "Halcyon",
      "disqualified",
    ]);
    expect(buildWatchSubtitleParts({ group: "G", ranked: 98 })).toEqual(["G", "n/a"]);
    expect(buildWatchSubtitleParts({ group: "G", ranked: 99 })).toEqual(["G", "not shown"]);
    // A genuine numeric rank is untouched.
    expect(buildWatchSubtitleParts({ group: "G", ranked: 5 })).toEqual(["G", "rank #5"]);
  });

  it("shows n/a and not shown statuses too", () => {
    expect(
      buildWatchSubtitleParts({ group: "G", rankStatus: "n/a" }),
    ).toEqual(["G", "n/a"]);
    expect(
      buildWatchSubtitleParts({ group: "G", rankStatus: "not shown" }),
    ).toEqual(["G", "not shown"]);
  });

  it("appends the upload timestamp after the uploader when uploadedAt is present", () => {
    const parts = buildWatchSubtitleParts({
      uploader: "Admin User",
      group: "Fairlight",
      uploadedAt: "2026-08-05T12:34:56.000Z",
    });
    expect(parts).toEqual([
      "Fairlight",
      "uploaded by Admin User",
      "uploaded 2026-08-05",
    ]);
  });

  it("omits the upload timestamp when absent, empty, or non-string", () => {
    expect(buildWatchSubtitleParts({ group: "G" })).toEqual(["G"]);
    expect(buildWatchSubtitleParts({ group: "G", uploadedAt: "  " })).toEqual(["G"]);
    expect(buildWatchSubtitleParts({ group: "G", uploadedAt: 42 })).toEqual(["G"]);
  });

  it("returns an empty cluster for empty metadata", () => {
    expect(buildWatchSubtitleParts({})).toEqual([]);
  });
});

describe("buildWatchSubtitleTags (link tags per prod info)", () => {
  it("links fields with a browse filter: uploader, groups, platforms, type, party, year", () => {
    const tags = buildWatchSubtitleTags({
      uploader: "Admin User",
      groups: ["Fairlight", "TRSI"],
      platforms: ["MS-DOS"],
      type: "demo",
      releaseParty: "The Gathering",
      releaseDate: "1997-03-15",
    });
    expect(tags).toEqual([
      { text: "Fairlight", href: "#/browse?group=Fairlight", tooltip: "group: Fairlight" },
      { text: "TRSI", href: "#/browse?group=TRSI", tooltip: "group: TRSI" },
      { text: "MS-DOS", href: "#/browse?platform=MS-DOS", tooltip: "platform: MS-DOS" },
      { text: "demo", href: "#/browse?type=demo", tooltip: "type: demo" },
      { text: "The Gathering", href: "#/browse?party=The+Gathering", tooltip: "party: The Gathering" },
      { text: "1997", href: "#/browse?year=1997", tooltip: "year: 1997" },
      { text: "uploaded by Admin User", href: "#/browse?uploader=Admin+User", tooltip: "uploader: Admin User" },
    ]);
  });

  it("URL-encodes special characters in the filter value", () => {
    const tags = buildWatchSubtitleTags({ group: "Razor 1911 & Friends" });
    expect(tags[0].href).toBe("#/browse?group=Razor+1911+%26+Friends");
    const partyTags = buildWatchSubtitleTags({ releaseParty: "C & D" });
    expect(partyTags[0].href).toBe("#/browse?party=C+%26+D");
  });

  it("keeps only competition-result parts (rank/status) as plain text tags", () => {
    const tags = buildWatchSubtitleTags({
      releaseParty: "The Gathering",
      releaseDate: "1997-03-15",
      rankStatus: "disqualified",
    });
    expect(tags).toEqual([
      { text: "The Gathering", href: "#/browse?party=The+Gathering", tooltip: "party: The Gathering" },
      { text: "1997", href: "#/browse?year=1997", tooltip: "year: 1997" },
      { text: "disqualified", tooltip: "status: disqualified" },
    ]);
  });

  it("legacy single group/platform fallbacks become link tags", () => {
    const tags = buildWatchSubtitleTags({ group: "Solo", platform: "C64" });
    expect(tags).toEqual([
      { text: "Solo", href: "#/browse?group=Solo", tooltip: "group: Solo" },
      { text: "C64", href: "#/browse?platform=C64", tooltip: "platform: C64" },
    ]);
  });

  it("renders the upload timestamp as a plain tag (no browse link)", () => {
    const tags = buildWatchSubtitleTags({
      group: "G",
      uploadedAt: "2026-08-05T12:34:56.000Z",
    });
    expect(tags).toEqual([
      { text: "G", href: "#/browse?group=G", tooltip: "group: G" },
      { text: "uploaded 2026-08-05", tooltip: "uploaded: 2026-08-05T12:34:56.000Z" },
    ]);
  });

  it("parts derive from tags (same order, texts only)", () => {
    const meta = { uploader: "O", group: "G", platform: "P", type: "t", ranked: 5 };
    expect(buildWatchSubtitleParts(meta)).toEqual(
      buildWatchSubtitleTags(meta).map((tag) => tag.text),
    );
  });
});
