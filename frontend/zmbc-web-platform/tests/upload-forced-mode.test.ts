/**
 * Unit tests for the upload.ts forced-mode DOM wiring.
 *
 * When the operator forces transcode settings (via `ZMBC_TRANSCODE_FORCED`,
 * read through `src/transcode-config.ts`), `renderUpload()` must:
 *   - hide `#upload-avi-settings-options` (the Compression / Zstd / GOP rows),
 *     and
 *   - show `#upload-avi-settings-locked-note` describing the effective
 *     settings.
 *
 * The upload page's `#upload-avi-settings` panel stays hidden until an AVI
 * file is dropped (the panel-after-drop flow is E2E-covered only for
 * `#/encode` in `encode-forced-settings.spec.ts`), so this unit test asserts
 * the wiring on the `hidden` property of the inner elements directly, not
 * computed visibility — same level as `encode-forced-mode.test.ts`.
 *
 * The `zmbc-encoder-wasm` WASM module is mocked so `renderUpload()`'s
 * `await encoderInit()` resolves without loading real WASM. `PouetSearch`
 * (constructed at module scope in `DEFAULT_STATE`) only stores its callback
 * in the constructor, so it is jsdom-safe without mocking.
 *
 * @vitest-environment jsdom
 */

import { describe, it, expect, vi, afterEach } from "vitest";

// Mock the encoder WASM module: `renderUpload` awaits `encoderInit()` (the
// default export) at the top of the render path. `probe_avi_details` is only
// used by the file-drop flow, never here.
vi.mock("zmbc-encoder-wasm", () => ({
  default: vi.fn(async () => {}),
  probe_avi_details: vi.fn(() => null),
}));

// `renderUpload` is a signed-in view: without a session it renders the gate and
// returns before the portal exists. These tests are about the settings wiring.
vi.mock("../src/auth", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/auth")>()),
  getCurrentUser: vi.fn(async () => ({
    id: "user_x",
    name: "Tester",
    username: "tester",
    email: "t@x.test",
    avatar: "👤",
  })),
}));

import { renderUpload } from "../src/upload";

// ── Helpers ────────────────────────────────────────────────────────────

/** Create a container attached to the document (renderUpload reads elements
 *  via `document.getElementById`), run the render, and return the container. */
async function renderUploadIntoDocument(): Promise<HTMLElement> {
  const container = document.createElement("div");
  document.body.appendChild(container);
  await renderUpload(container);
  return container;
}

function optionsEl(container: HTMLElement): HTMLElement {
  const el = container.querySelector("#upload-avi-settings-options");
  expect(el).not.toBeNull();
  return el as HTMLElement;
}

function noteEl(container: HTMLElement): HTMLElement {
  const el = container.querySelector("#upload-avi-settings-locked-note");
  expect(el).not.toBeNull();
  return el as HTMLElement;
}

/** Clear every runtime global and the DOM between tests. */
afterEach(() => {
  delete window.ZMBC_TRANSCODE_DEFAULTS;
  delete window.ZMBC_TRANSCODE_FORCED;
  delete (globalThis as { AudioEncoder?: unknown }).AudioEncoder;
  document.body.innerHTML = "";
});

// ═══════════════════════════════════════════════════════════════════
describe("renderUpload — forced transcode settings wiring", () => {
  it("hides the options and shows the locked note when settings are forced", async () => {
    window.ZMBC_TRANSCODE_FORCED = {
      compression: "zstd",
      zstdLevel: 19,
      gopSize: 256,
    };

    const container = await renderUploadIntoDocument();

    // Transcode rows hidden…
    expect(optionsEl(container).hidden).toBe(true);
    // …and the locked note visible with the effective settings.
    const note = noteEl(container);
    expect(note.hidden).toBe(false);
    // The audio fields fall back to the upload portal's code defaults
    // (Opus at the 256 kbps ceiling), not to FLAC.
    expect(note.textContent).toBe(
      "Settings locked by the operator: Zstd · level 19 · 256 frames · Opus 256 kbps",
    );
  });

  it("keeps the options visible and the note hidden when nothing is forced", async () => {
    const container = await renderUploadIntoDocument();

    expect(optionsEl(container).hidden).toBe(false);
    expect(noteEl(container).hidden).toBe(true);
  });

  it("hides the options for a partial forced config (one field only)", async () => {
    // Forcing any single field must trigger the hidden mode.
    window.ZMBC_TRANSCODE_FORCED = { gopSize: 128 };

    const container = await renderUploadIntoDocument();

    expect(optionsEl(container).hidden).toBe(true);
    expect(noteEl(container).hidden).toBe(false);
  });

  it("shows the note with the effective forced values, not the defaults", async () => {
    window.ZMBC_TRANSCODE_DEFAULTS = { zstdLevel: 6 };
    window.ZMBC_TRANSCODE_FORCED = { compression: "zlib", zstdLevel: 3, gopSize: 64 };

    const container = await renderUploadIntoDocument();

    expect(noteEl(container).textContent).toBe(
      "Settings locked by the operator: Zlib · level 3 · 64 frames · Opus 256 kbps",
    );
  });

  it("defaults to a fast .zmbc: zstd level 6 with Opus at 256 kbps", async () => {
    // Nothing configured and nothing forced — the code defaults are what an
    // upload gets, and they exist to keep the browser encode quick (the
    // smaller delivery file is a later server-side pass). The same values are
    // pinned end-to-end by the header assertions in upload-multi-avi.spec.ts.
    //
    // jsdom has no WebCodecs `AudioEncoder`, and the portal degrades the audio
    // switch to FLAC without one — so stand in the browser capability the
    // defaults assume (Opus support) before rendering.
    (globalThis as { AudioEncoder?: unknown }).AudioEncoder = {
      isConfigSupported: async () => ({ supported: true }),
    };

    const container = await renderUploadIntoDocument();

    // Video: zstd (toggle data-value 1), at the fast level, not zlib/19.
    const zstdBtn = container.querySelector('#upload-comp-toggle .toggle-btn[data-value="1"]');
    expect(zstdBtn?.classList.contains("active")).toBe(true);
    expect((container.querySelector("#upload-zstd-level") as HTMLInputElement).value).toBe("6");

    // Audio: Opus at the bitrate ceiling, not FLAC.
    const opusBtn = container.querySelector('#upload-audio-toggle .toggle-btn[data-value="opus"]');
    const flacBtn = container.querySelector('#upload-audio-toggle .toggle-btn[data-value="flac"]');
    expect(opusBtn?.classList.contains("active")).toBe(true);
    expect(flacBtn?.classList.contains("active")).toBe(false);
    expect((container.querySelector("#upload-opus-bitrate") as HTMLInputElement).value).toBe("256");
    expect(container.querySelector("#upload-opus-bitrate-val")?.textContent).toBe("256 kbps");
  });

  it("pre-fills the settings controls from ZMBC_TRANSCODE_DEFAULTS when not forced", async () => {
    window.ZMBC_TRANSCODE_DEFAULTS = { compression: "zlib", zstdLevel: 6, gopSize: 128 };

    const container = await renderUploadIntoDocument();

    // Options stay visible when nothing is forced.
    expect(optionsEl(container).hidden).toBe(false);
    expect(noteEl(container).hidden).toBe(true);

    // The controls reflect the configured defaults (slider + GOP input).
    const zstdSlider = container.querySelector("#upload-zstd-level") as HTMLInputElement;
    expect(zstdSlider.value).toBe("6");
    const gopInput = container.querySelector("#upload-gop-size") as HTMLInputElement;
    expect(gopInput.value).toBe("128");

    // syncTranscodeControls marks the matching compression toggle active —
    // zlib (data-value 0), not zstd (data-value 1). (We assert the toggle
    // class rather than #upload-zstd-level-row's display because
    // updateCompressionUI() only runs on toggle clicks / file handling, not
    // during render.)
    const zlibBtn = container.querySelector('#upload-comp-toggle .toggle-btn[data-value="0"]');
    const zstdBtn = container.querySelector('#upload-comp-toggle .toggle-btn[data-value="1"]');
    expect(zlibBtn?.classList.contains("active")).toBe(true);
    expect(zstdBtn?.classList.contains("active")).toBe(false);
  });
});
