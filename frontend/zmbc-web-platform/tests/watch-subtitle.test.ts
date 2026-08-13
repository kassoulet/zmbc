/**
 * Unit tests for the watch page header subtitle cluster — the owner /
 * uploader attribution plus the metadata parts (groups, platforms, type,
 * release context) joined into the `· a · b · c` line.
 *
 * @vitest-environment jsdom
 */

import { describe, it, expect } from "vitest";
import { buildWatchSubtitleParts } from "../src/watch";

describe("buildWatchSubtitleParts", () => {
  it("leads the cluster with the labelled owner name", () => {
    const parts = buildWatchSubtitleParts({
      owner: "Editor User",
      group: "Fairlight",
      platform: "MS-DOS",
    });
    expect(parts[0]).toBe("uploaded by Editor User");
    expect(parts).toEqual(["uploaded by Editor User", "Fairlight", "MS-DOS"]);
  });

  it("omits the owner part when no owner is present", () => {
    const parts = buildWatchSubtitleParts({ group: "Fairlight" });
    expect(parts).toEqual(["Fairlight"]);
  });

  it("ignores empty or non-string owner values", () => {
    expect(buildWatchSubtitleParts({ owner: "  " })).toEqual([]);
    expect(buildWatchSubtitleParts({ owner: 42 })).toEqual([]);
  });

  it("builds the full cluster in order: owner · groups · platforms · type · party · year · rank", () => {
    const parts = buildWatchSubtitleParts({
      owner: "Admin User",
      groups: ["Fairlight", "TRSI"],
      platforms: ["MS-DOS", "Amiga"],
      type: "demo",
      releaseParty: "The Gathering",
      releaseDate: "1997-03-15",
      ranked: 3,
    });
    expect(parts).toEqual([
      "uploaded by Admin User",
      "Fairlight, TRSI",
      "MS-DOS, Amiga",
      "demo",
      "The Gathering",
      "1997",
      "rank #3",
    ]);
  });

  it("keeps legacy single group/platform fallbacks working", () => {
    const parts = buildWatchSubtitleParts({
      owner: "Editor User",
      group: "Solo",
      platform: "C64",
    });
    expect(parts).toEqual(["uploaded by Editor User", "Solo", "C64"]);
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
      "Halcyon, Da Jormas",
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

  it("returns an empty cluster for empty metadata", () => {
    expect(buildWatchSubtitleParts({})).toEqual([]);
  });
});
