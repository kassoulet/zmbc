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
 * aborted on `destroy()`). The same audit found two more views sharing a
 * decoder concurrently:
 *   - studio.ts: the scrubber's `input` handler fires `showPreviewFrame()`
 *     per event; rapid drags issued overlapping `decodeFrameAt` calls on the
 *     single shared streaming decoder. Fix: every preview decode is chained
 *     onto a module-level `_previewDecodeChain` promise, and `cleanupDecoder`
 *     resets the chain before freeing.
 *   - simple-player.ts: `exportPngSequence()` decoded EVERY frame via
 *     `decodeFrame(i)` on the shared decoder while `playLoop()` could still
 *     be mid-decode. Fix: export pauses playback first, then serializes each
 *     frame decode through the existing `pendingShowFrame` chain (kept
 *     `Promise<void>` and rejection-neutralized so a failed export can't
 *     poison the playback chain).
 *
 * This test statically scans all three views (no DOM / WASM) and fails if
 * someone "simplifies" any of them back onto an unserialized shared decoder.
 *
 * @vitest-environment node
 */

import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const SRC_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../src");
const watchSrc = readFileSync(path.join(SRC_DIR, "watch.ts"), "utf-8");
const studioSrc = readFileSync(path.join(SRC_DIR, "studio.ts"), "utf-8");
const simplePlayerSrc = readFileSync(path.join(SRC_DIR, "simple-player.ts"), "utf-8");

/** Extract the body of a method from `source` by brace-matching from its
 *  signature. Includes the signature line through the closing brace. */
function methodBodyIn(source: string, file: string, signaturePattern: RegExp): string {
  const sigMatch = signaturePattern.exec(source);
  expect(sigMatch, `method ${signaturePattern} not found in ${file}`).not.toBeNull();
  const open = source.indexOf("{", sigMatch!.index);
  let depth = 0;
  for (let i = open; i < source.length; i++) {
    if (source[i] === "{") depth++;
    else if (source[i] === "}") {
      depth--;
      if (depth === 0) return source.slice(sigMatch!.index, i + 1);
    }
  }
  throw new Error(`unbalanced braces for ${signaturePattern} in ${file}`);
}

/** Extract the body of a method from watch.ts (default target). */
function methodBody(signaturePattern: RegExp): string {
  return methodBodyIn(watchSrc, "watch.ts", signaturePattern);
}

describe("watch Pouët metadata link (lint)", () => {
  it("renders a hidden Pouët link that the sidecar loader can reveal", () => {
    expect(watchSrc).toMatch(/id="watch-pouet"[^>]*target="_blank"/);
    expect(watchSrc).toMatch(/pouetLink\.href = `https:\/\/www\.pouet\.net\/prod\.php\?which=\$\{pouetId\}`/);
    expect(watchSrc).toMatch(/pouetLink\.hidden = false/);
    expect(watchSrc).toMatch(/const manifest = await loadManifest\(\)/);
  });

  it("only enables the link for a positive integer Pouët ID", () => {
    expect(watchSrc).toMatch(/function normalizePouetId\(value: unknown\)/);
    expect(watchSrc).toMatch(/typeof value === "string"/);
  });
});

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

describe("studio preview-decode serialization (lint)", () => {
  const previewBody = methodBodyIn(
    studioSrc,
    "studio.ts",
    /async function showPreviewFrame\(frameIndex: number\)/,
  );
  const cleanupBody = methodBodyIn(studioSrc, "studio.ts", /function cleanupDecoder\(\)/);

  it("showPreviewFrame chains every decode onto the module-level _previewDecodeChain", () => {
    expect(
      previewBody,
      "preview decodes must be serialized through the shared promise chain",
    ).toMatch(/_previewDecodeChain = _previewDecodeChain\.then\(async \(\) =>/);
  });

  it("showPreviewFrame's decodeFrameAt call sits INSIDE the chain", () => {
    // Ordering proves the decode is queued onto the chain, not fired directly.
    const chainAt = previewBody.indexOf("_previewDecodeChain.then");
    const decodeAt = previewBody.indexOf("decodeFrameAt(");
    expect(chainAt, "chain assignment must precede the decode call").toBeGreaterThanOrEqual(0);
    expect(decodeAt, "decodeFrameAt must be present in showPreviewFrame").toBeGreaterThan(chainAt);
  });

  it("showPreviewFrame swallows decode errors so a stale chained decode can't reject the chain", () => {
    expect(previewBody, "decode errors must be caught inside the chain").toMatch(
      /await decoder\.decodeFrameAt\(idx\);[\s\S]*?catch/,
    );
  });

  it("cleanupDecoder resets the chain before freeing the decoder", () => {
    expect(cleanupBody, "cleanupDecoder must reset the preview chain").toMatch(
      /_previewDecodeChain = Promise\.resolve\(\);/,
    );
    const resetAt = cleanupBody.indexOf("_previewDecodeChain = Promise.resolve()");
    const freeAt = cleanupBody.indexOf("free?.()");
    expect(
      resetAt >= 0 && (freeAt < 0 || resetAt < freeAt),
      "chain reset must happen before (or without) freeing the decoder",
    ).toBe(true);
  });
});

describe("simple-player export-decode serialization (lint)", () => {
  const exportBody = methodBodyIn(
    simplePlayerSrc,
    "simple-player.ts",
    /private async exportPngSequence\(\)/,
  );

  it("exportPngSequence pauses playback before decoding (exclusive decoder access)", () => {
    // Either the inline pair or the dedicated pause() helper (which sets
    // playing=false + updates the button + suspends audio) satisfies the
    // invariant that playback is stopped before export decodes frames.
    expect(exportBody, "export must stop the play loop first").toMatch(
      /this\.playing = false;\s*this\.updatePlayButton\(\);|this\.pause\(\)/,
    );
  });

  it("exportPngSequence serializes every frame decode through the pendingShowFrame chain", () => {
    expect(exportBody, "frame decodes must chain onto pendingShowFrame").toMatch(
      /const decodeP = this\.pendingShowFrame\.then\(\(\) => this\.decoder\.decodeFrame\(i\)\);/,
    );
    expect(exportBody, "the typed decode promise must be awaited").toMatch(
      /const pixels = await decodeP;/,
    );
  });

  it("exportPngSequence keeps pendingShowFrame Promise<void> and rejection-neutralized", () => {
    // Neutralizing the chain means a failed export can't leave a rejected
    // promise behind that the play loop / seekTo would chain onto.
    expect(exportBody).toMatch(
      /this\.pendingShowFrame = decodeP\.then\(\(\) => undefined, \(\) => undefined\);/,
    );
  });

  it("exportPngSequence decodes each frame exactly once (no duplicate decode calls)", () => {
    // Anti-duplication guard: the chain regex above proves the decode is
    // serialized; this just ensures the loop doesn't grow a second direct
    // decodeFrame(i) call that would bypass the chain.
    const direct = exportBody.match(/this\.decoder\.decodeFrame\(i\)/g);
    expect(direct?.length ?? 0, "decodeFrame(i) must appear exactly once").toBe(1);
  });
});
