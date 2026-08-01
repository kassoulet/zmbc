/**
 * Lint-style regression guard for the "click Play and nothing happens" bug
 * (2026-08-01, see docs/KANBAN.md → watch playback stall).
 *
 * Root cause: `WatchApp.init()` fire-and-forgets `_generateThumbnailGrid()`,
 * which used to decode its ~51 far-flung frames on the SAME streaming
 * `Decoder` instance used by playback. The streaming state machine
 * (`decodeFrameStreaming`: `_currentBlockIndex`, `_frameQueue`, `_nextQueue`,
 * prefetch pipeline) is NOT re-entrant — the grid's far seeks reset the
 * playback decoder's state mid-`showFrame`, so `await decodeFrameAt(1)` never
 * resolves, `_decodingFrame` stays true, and the rAF loop skips forever.
 *
 * The fix gives the grid its OWN `Decoder` + worker (freed in `finally`, and
 * aborted on `destroy()`). This test statically scans `watch.ts` (no DOM /
 * WASM) and fails if someone "simplifies" the generator back onto the shared
 * playback decoder.
 *
 * @vitest-environment node
 */

import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const WATCH_FILE = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "../src/watch.ts",
);
const watchSrc = readFileSync(WATCH_FILE, "utf-8");

/** Extract the body of a method by brace-matching from its signature. */
function methodBody(signaturePattern: RegExp): string {
  const sigMatch = signaturePattern.exec(watchSrc);
  expect(sigMatch, `method ${signaturePattern} not found in watch.ts`).not.toBeNull();
  const open = watchSrc.indexOf("{", sigMatch!.index);
  let depth = 0;
  for (let i = open; i < watchSrc.length; i++) {
    if (watchSrc[i] === "{") depth++;
    else if (watchSrc[i] === "}") {
      depth--;
      if (depth === 0) return watchSrc.slice(sigMatch!.index, i + 1);
    }
  }
  throw new Error(`unbalanced braces for ${signaturePattern}`);
}

describe("watch thumbnail-grid decoder isolation (lint)", () => {
  const gridBody = methodBody(/private async _generateThumbnailGrid\(\)/);
  const destroyBody = methodBody(/destroy\(\): void/);

  it("_generateThumbnailGrid creates its own Decoder instance", () => {
    expect(gridBody, "grid generator must construct a new Decoder").toMatch(/new Decoder\(/);
  });

  it("_generateThumbnailGrid creates its own decode worker", () => {
    expect(gridBody, "grid decoder must be backed by its own worker").toMatch(/new Worker\(/);
  });

  it("_generateThumbnailGrid passes the DEDICATED decoder to generateThumbnailGrid", () => {
    // The instance it constructs (e.g. `gridDecoder`) must be the one handed
    // to generateThumbnailGrid — not a second, unrelated decoder.
    const constructed = gridBody.match(/const\s+([a-zA-Z][a-zA-Z0-9_]*)\s*=\s*new\s+Decoder\(/);
    expect(constructed, "grid generator must construct a named dedicated decoder").not.toBeNull();
    const name = constructed![1];
    expect(gridBody, "dedicated decoder must be passed to generateThumbnailGrid").toMatch(
      new RegExp(`generateThumbnailGrid\\(\\s*${name}\\s*,`),
    );
  });

  it("_generateThumbnailGrid does NOT reuse the playback decoder (the regression)", () => {
    expect(
      gridBody,
      "grid generator must NOT pass `this.decoder` — the shared streaming decoder is not re-entrant and sharing it stalls playback",
    ).not.toMatch(/generateThumbnailGrid\(\s*this\.decoder/);
    expect(
      gridBody,
      "grid generator must not call loadStreaming on the playback decoder for the grid",
    ).not.toMatch(/this\.decoder\.loadStreaming/);
  });

  it("_generateThumbnailGrid frees the dedicated decoder on every path", () => {
    expect(gridBody, "grid decoder must be freed in a finally block").toMatch(/finally/);
    expect(gridBody, "grid decoder must call free()").toMatch(/\.free\(\)/);
  });

  it("destroy() aborts in-flight grid generation", () => {
    expect(destroyBody, "destroy() must abort the grid AbortController").toMatch(
      /_thumbGridAbort\?\.abort\(\)/,
    );
  });
});
