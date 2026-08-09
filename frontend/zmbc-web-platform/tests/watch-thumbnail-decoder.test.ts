/**
 * Lint-style regression guards for the watch player's thumbnail slider.
 *
 * The watch scrubber preview must use the **server-generated thumbgrid**
 * (AVIF contact sheet, fixed 8-col geometry — no layout.json) and MUST
 * NOT decode video frames —
 * neither by building a grid in-browser (the old `_generateThumbnailGrid`
 * decoded ~51 frames on a dedicated decoder) nor by per-hover `decodeFrameAt`
 * on the shared streaming decoder (the pre-2026-08-01 "click Play and
 * nothing happens" bug: the streaming state machine is not re-entrant, a
 * far seek mid-`showFrame` left `_decodingFrame` set and the rAF loop
 * skipped forever).
 *
 * The studio + simple-player guards below cover the same bug class in the
 * other two views (cell-only preview, export-decode serialization). This
 * test statically scans all three views (no DOM / WASM) and fails if
 * anyone reintroduces a video-decode path into the scrubber.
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

describe("watch scrubber uses the server thumbgrid (lint)", () => {
  const gridBody = methodBody(/private async _loadServerThumbgrid\(\)/);

  it("loads the pre-built server thumbgrid", () => {
    expect(gridBody, "must call loadServerThumbgrid").toMatch(/loadServerThumbgrid\(/);
  });

  it("never constructs a decoder, worker, or decode for the grid", () => {
    expect(gridBody, "server grid needs no Decoder").not.toMatch(/new Decoder\(/);
    expect(gridBody, "server grid needs no Worker").not.toMatch(/new Worker\(/);
    expect(gridBody, "server grid must not decode video frames").not.toMatch(/decodeFrameAt\(/);
  });

  it("watch imports loadServerThumbgrid, not the in-browser grid builder", () => {
    expect(watchSrc).toMatch(/loadServerThumbgrid/);
    expect(watchSrc).not.toMatch(/generateThumbnailGrid/);
  });

  it("scrubber hover never decodes a video frame (grid only)", () => {
    const moveStart = watchSrc.indexOf('scrubberWrapper.addEventListener("mousemove"');
    const leaveStart = watchSrc.indexOf('scrubberWrapper.addEventListener("mouseleave"');
    expect(moveStart, "mousemove handler must exist").toBeGreaterThanOrEqual(0);
    expect(leaveStart, "mouseleave must follow mousemove").toBeGreaterThan(moveStart);
    const moveBody = watchSrc.slice(moveStart, leaveStart);
    expect(moveBody, "hover preview must not decode video").not.toMatch(/decodeFrameAt\(/);
    expect(moveBody, "hover preview must not debounce a decode").not.toMatch(/setTimeout/);
  });

  it("watch template has no scrubber preview canvas (grid div only)", () => {
    expect(watchSrc).toMatch(/id="scrubber-preview-grid"/);
    expect(watchSrc).not.toMatch(/id="scrubber-preview-canvas"/);
  });
});

describe("studio thumbnail preview is cell-only (lint)", () => {
  const previewBody = methodBodyIn(
    studioSrc,
    "studio.ts",
    /function showPreviewGop\(gop: number\)/,
  );
  const cleanupBody = methodBodyIn(studioSrc, "studio.ts", /function cleanupDecoder\(\)/);

  it("showPreviewGop never decodes a video frame (cell crop only)", () => {
    expect(previewBody, "preview must not decode video frames").not.toMatch(/decodeFrameAt\(/);
    expect(previewBody, "preview must not read decoder pixels").not.toMatch(/result\.pixels/);
    expect(previewBody, "preview must position the thumbgrid cell").toMatch(
      /backgroundPosition/,
    );
  });

  it("showPreviewGop no longer needs the streaming decoder / chain", () => {
    expect(previewBody, "no decoder reference in the cell preview").not.toMatch(/decoder\./);
    expect(previewBody, "no chained decode promise").not.toMatch(/_previewDecodeChain/);
  });

  it("studio template has a cell display, no frame canvas or scrubber", () => {
    expect(studioSrc).toMatch(/id="studio-thumb-cell"/);
    expect(studioSrc, "frame-decode canvas must be gone").not.toMatch(/id="studio-thumb-canvas"/);
    expect(studioSrc, "GOP scrubber must be gone").not.toMatch(/id="studio-thumb-scrubber"/);
  });

  it("cleanupDecoder no longer resets a preview decode chain", () => {
    expect(cleanupBody, "no chain reset in cleanup").not.toMatch(/_previewDecodeChain/);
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
