/**
 * Unit tests for the encode.ts forced-mode DOM wiring.
 *
 * When the operator forces transcode settings (via `ZMBC_TRANSCODE_FORCED`,
 * read through `src/transcode-config.ts`), `renderEncode()` must:
 *   - hide `.encode-settings-options` (the Compression / GOP sections), and
 *   - show `.encode-settings-locked-note` describing the effective settings.
 *
 * The encode page's `#settings-panel` stays hidden until a valid AVI file is
 * dropped (that flow is covered by the Playwright E2E in
 * `encode-forced-settings.spec.ts`), so this unit test asserts the wiring on
 * the `hidden` property of the inner elements directly, not computed
 * visibility.
 *
 * The `zmbc-encoder-wasm` WASM module is mocked so `renderEncode()`'s
 * `await init()` resolves without loading real WASM.
 *
 * @vitest-environment jsdom
 */

import { describe, it, expect, vi, afterEach } from "vitest";

// Mock the encoder WASM module: `renderEncode` awaits `init()` at the top of
// the render path; resolving instantly keeps this test focused on the DOM
// wiring. `probe_avi_details` is only used by the file-drop flow, never here.
vi.mock("zmbc-encoder-wasm", () => ({
  default: vi.fn(async () => {}),
  probe_avi_details: vi.fn(() => null),
}));

import { renderEncode } from "../src/encode";

// ── Helpers ────────────────────────────────────────────────────────────

/** The container from the most recent render, so afterEach can tear it down. */
let lastContainer: HTMLElement | null = null;

/** Create a container attached to the document (renderEncode reads elements
 *  via `document.getElementById`), run the render, and return the container. */
async function renderEncodeIntoDocument(): Promise<HTMLElement> {
  const container = document.createElement("div");
  document.body.appendChild(container);
  lastContainer = container;
  await renderEncode(container);
  return container;
}

function optionsEl(container: HTMLElement): HTMLElement {
  const el = container.querySelector(".encode-settings-options");
  expect(el).not.toBeNull();
  return el as HTMLElement;
}

function noteEl(container: HTMLElement): HTMLElement {
  const el = container.querySelector(".encode-settings-locked-note");
  expect(el).not.toBeNull();
  return el as HTMLElement;
}

/** Clear every runtime global, tear down the view's listeners, restore mocks,
 *  and clear the DOM between tests — so the window-level keydown listener
 *  registered by bindEvents doesn't leak across cases. */
afterEach(() => {
  delete window.ZMBC_TRANSCODE_DEFAULTS;
  delete window.ZMBC_TRANSCODE_FORCED;
  (lastContainer as any)?.__encodeCleanup?.();
  lastContainer = null;
  vi.restoreAllMocks();
  document.body.innerHTML = "";
});

// ═══════════════════════════════════════════════════════════════════
describe("renderEncode — forced transcode settings wiring", () => {
  it("hides the options and shows the locked note when settings are forced", async () => {
    window.ZMBC_TRANSCODE_FORCED = {
      compression: "zstd",
      zstdLevel: 19,
      gopSize: 256,
    };

    const container = await renderEncodeIntoDocument();

    // Options (Compression + GOP sections) hidden…
    expect(optionsEl(container).hidden).toBe(true);
    // …and the locked note visible with the effective settings.
    const note = noteEl(container);
    expect(note.hidden).toBe(false);
    expect(note.textContent).toBe(
      "Settings locked by the operator: Zstd · level 19 · 256 frames · FLAC level 5",
    );
  });

  it("keeps the options visible and the note hidden when nothing is forced", async () => {
    const container = await renderEncodeIntoDocument();

    expect(optionsEl(container).hidden).toBe(false);
    expect(noteEl(container).hidden).toBe(true);
  });

  it("hides the options for a partial forced config (one field only)", async () => {
    // Forcing any single field must trigger the hidden mode.
    window.ZMBC_TRANSCODE_FORCED = { gopSize: 128 };

    const container = await renderEncodeIntoDocument();

    expect(optionsEl(container).hidden).toBe(true);
    expect(noteEl(container).hidden).toBe(false);
  });

  it("shows the note with the effective forced values, not the defaults", async () => {
    window.ZMBC_TRANSCODE_DEFAULTS = { zstdLevel: 6 };
    window.ZMBC_TRANSCODE_FORCED = { compression: "zlib", zstdLevel: 3, gopSize: 64 };

    const container = await renderEncodeIntoDocument();

    expect(noteEl(container).textContent).toBe(
      "Settings locked by the operator: Zlib · level 3 · 64 frames · FLAC level 5",
    );
  });

  it("pre-fills the settings controls from ZMBC_TRANSCODE_DEFAULTS when not forced", async () => {
    window.ZMBC_TRANSCODE_DEFAULTS = { compression: "zlib", zstdLevel: 6, gopSize: 128 };

    const container = await renderEncodeIntoDocument();

    // Options stay visible when nothing is forced.
    expect(optionsEl(container).hidden).toBe(false);
    expect(noteEl(container).hidden).toBe(true);

    // The controls reflect the configured defaults (slider + GOP input).
    const zstdSlider = container.querySelector("#zstd-level") as HTMLInputElement;
    expect(zstdSlider.value).toBe("6");
    const gopInput = container.querySelector("#gop-size") as HTMLInputElement;
    expect(gopInput.value).toBe("128");
    // zlib selected → the Zstd level row is collapsed out of view.
    const zstdRow = container.querySelector("#zstd-level-row") as HTMLElement;
    expect(zstdRow.style.display).toBe("none");
  });

  it("detaches the window keydown listener when the view is torn down", async () => {
    const removeSpy = vi.spyOn(window, "removeEventListener");

    const container = await renderEncodeIntoDocument();

    // bindEvents registers exactly one window-level listener (Escape cancels
    // an in-flight encoding); __encodeCleanup must detach it.
    const cleanup = (container as any).__encodeCleanup as (() => void) | undefined;
    expect(cleanup).toBeTypeOf("function");
    cleanup!();

    const keydownCalls = removeSpy.mock.calls.filter(([type]) => type === "keydown");
    expect(keydownCalls.length).toBeGreaterThanOrEqual(1);
    expect(keydownCalls[0][1]).toBeTypeOf("function");
  });

  it("registers only one window keydown listener after two in-place renders", async () => {
    const addSpy = vi.spyOn(window, "addEventListener");
    const removeSpy = vi.spyOn(window, "removeEventListener");

    // Same container — renderEncode reuses it in place ("Encode another").
    const container = await renderEncodeIntoDocument();
    await renderEncode(container);

    const keydownAdds = addSpy.mock.calls.filter(([type]) => type === "keydown").length;
    const keydownRemoves = removeSpy.mock.calls.filter(([type]) => type === "keydown").length;

    // bindEvents registers one keydown listener per render; the prevCleanup
    // guard at the top of renderEncode must detach the previous one before
    // re-registering — otherwise the net count grows by one per re-render and
    // Escape-to-cancel would fire once per stale listener.
    expect(keydownAdds).toBe(2);
    expect(keydownRemoves).toBe(1);
    expect(keydownAdds - keydownRemoves).toBe(1);
  });
});
