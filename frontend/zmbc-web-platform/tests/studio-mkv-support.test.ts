// @vitest-environment jsdom
//
// The studio used to be `.zmbc`-only: its header came out of the wasm decoder
// and its save target was a `<stem>.meta.json` beside a `.zmbc`. A catalogued
// `av1_mkv` entry was refused with "The studio only edits videos hosted on
// this site." — which was both wrong (it *is* hosted here) and no longer true
// now that the header is read from the container itself (`loadMkvHeader`).
// These are the gates that decide whether the page opens at all.

import { describe, expect, it } from "vitest";
import { isMkvUrl, studioMetaFilename, studioRefusal } from "../src/studio";

const KEY = "/lowres-stream/u/ua4380fcb/d2229f-xtal_004.mkv";

describe("studio on an AV1 .mkv rendition", () => {
  it("derives the same sidecar name convention as a .zmbc", () => {
    expect(studioMetaFilename(KEY)).toBe("d2229f-xtal_004.meta.json");
    expect(studioMetaFilename(KEY.replace(/\.mkv$/, ".zmbc"))).toBe(
      "d2229f-xtal_004.meta.json",
    );
  });

  it("opens a rendition instead of refusing it as not hosted", () => {
    expect(studioRefusal(KEY)).toBeNull();
  });

  it("still refuses a file this editor cannot open, and says which", () => {
    expect(studioRefusal("/lowres-stream/u/ua4380fcb/notes.txt")).toMatch(
      /only edits \.zmbc captures and AV1 \.mkv renditions/,
    );
  });

  it("recognises the container from the URL alone", () => {
    expect(isMkvUrl(KEY)).toBe(true);
    expect(isMkvUrl(`${KEY}?v=abc`)).toBe(true);
    expect(isMkvUrl(KEY.replace(/\.mkv$/, ".zmbc"))).toBe(false);
  });
});
