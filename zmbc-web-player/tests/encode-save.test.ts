/**
 * Unit tests for the save-to-collection flow in encode.ts.
 *
 * Tests two layers:
 *   1. `buildSavePayload()` — pure function: metadata extraction from
 *      `AviMetadata` into the `addVideo` payload shape.
 *   2. `saveToCollection()` — integration with mocked `addVideo`: verifies
 *      the `savedToCollection` state flag, early-return guards, and the
 *      success/error DOM update paths.
 */

import { describe, it, expect, beforeEach, afterEach, beforeAll, afterAll, vi } from "vitest";

// ── Mock addVideo ───────────────────────────────────────────────────────

const { addVideo } = vi.hoisted(() => ({ addVideo: vi.fn() }));
vi.mock("../src/storage", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/storage")>();
  return { ...actual, addVideo };
});

// ═══════════════════════════════════════════════════════════════════════
// AviMetadata shape (matches the wasm-bindgen struct fields)
// ═══════════════════════════════════════════════════════════════════════

interface TestAviMetadata {
  width: number;
  height: number;
  frame_count: number;
  fps_num: number;
  fps_den: number;
  is_zmbv: boolean;
  has_audio: boolean;
  audio_channels: number;
  audio_sample_rate: number;
  audio_bits_per_sample: number;
  free: () => void;
}

function makeMeta(overrides: Partial<TestAviMetadata> = {}): TestAviMetadata {
  return {
    width: 320,
    height: 200,
    frame_count: 100,
    fps_num: 60,
    fps_den: 1,
    is_zmbv: true,
    has_audio: false,
    audio_channels: 0,
    audio_sample_rate: 0,
    audio_bits_per_sample: 0,
    free: vi.fn(),
    ...overrides,
  };
}

// ── DOM stubs ───────────────────────────────────────────────────────────

let elements: Record<string, any>;

function makeMockEl(tag: string, overrides: Record<string, any> = {}): any {
  return {
    tagName: tag.toUpperCase(),
    textContent: "",
    hidden: false,
    disabled: false,
    className: "",
    style: {},
    classList: {
      add: vi.fn(),
      remove: vi.fn(),
      contains: vi.fn().mockReturnValue(false),
    },
    querySelector: vi.fn().mockReturnValue(null),
    querySelectorAll: vi.fn().mockReturnValue([]),
    addEventListener: vi.fn(),
    appendChild: vi.fn(),
    removeChild: vi.fn(),
    click: vi.fn(),
    ...overrides,
  };
}

beforeAll(() => {
  // Preserve the native URL constructor — encode.ts uses `new URL(...)`.
  const _nativeURL = globalThis.URL;
  vi.stubGlobal("URL", class extends _nativeURL {
    static createObjectURL = vi.fn((_: any) => "blob:mock-url");
    static revokeObjectURL = vi.fn();
  } as any);

  (globalThis as any).window = {
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    location: { hash: "" },
  };
  (globalThis as any).history = {};
  (globalThis as any).setTimeout = (fn: Function) => fn();
  (globalThis as any).performance = { now: () => 0 };

  elements = {};
  (globalThis as any).document = {
    getElementById: (id: string) => elements[id] ?? null,
    createElement: (tag: string) => makeMockEl(tag),
    body: makeMockEl("body"),
    querySelectorAll: () => [],
  };
});

afterAll(() => {
  vi.unstubAllGlobals();
});

/**
 * Set up fresh mock elements before each test.
 * Returns the `saveToCollection` function from a fresh dynamic import.
 */
async function setup() {
  addVideo.mockReset();

  const saveBtn = makeMockEl("button");
  saveBtn._downloadText = makeMockEl("span", { textContent: "Save to Collection" });
  saveBtn.querySelector = vi.fn().mockReturnValue(saveBtn._downloadText);

  elements["save-to-collection-btn"] = saveBtn;
  elements["save-status"] = makeMockEl("div", { hidden: true, textContent: "" });
  elements["encode-btn"] = makeMockEl("button");
  elements["encode-status"] = makeMockEl("div");
  elements["settings-panel"] = makeMockEl("div");
  elements["progress-section"] = makeMockEl("div");
  elements["result-section"] = makeMockEl("div");
  elements["file-info"] = makeMockEl("div");
  elements["file-name"] = makeMockEl("span");
  elements["file-validity"] = makeMockEl("span");
  elements["file-info-grid"] = makeMockEl("div");
  elements["memory-warning"] = makeMockEl("div");
  elements["comp-toggle"] = makeMockEl("div", { querySelectorAll: () => [] });
  elements["zstd-level-row"] = makeMockEl("div", { style: {} });
  elements["zstd-level"] = makeMockEl("div");
  elements["zstd-level-val"] = makeMockEl("div");
  elements["gop-size"] = makeMockEl("div");
}

// ═══════════════════════════════════════════════════════════════════════
describe("buildSavePayload", () => {

  it("extracts width and height from AviMetadata", async () => {
    const { buildSavePayload } = await import("../src/encode");
    const meta = makeMeta({ width: 640, height: 480 });

    const payload = buildSavePayload(meta as any, "test.avi", new Uint8Array(100), 1);

    expect(payload.width).toBe(640);
    expect(payload.height).toBe(480);
  });

  it("extracts frameCount, framerateNum, framerateDen", async () => {
    const { buildSavePayload } = await import("../src/encode");
    const meta = makeMeta({
      frame_count: 42,
      fps_num: 5012,
      fps_den: 100,
    });

    const payload = buildSavePayload(meta as any, "vfr.avi", new Uint8Array(10), 1);

    expect(payload.frameCount).toBe(42);
    expect(payload.framerateNum).toBe(5012);
    expect(payload.framerateDen).toBe(100);
  });

  it("maps has_audio=true → audioCodec=1 (FLAC)", async () => {
    const { buildSavePayload } = await import("../src/encode");
    const meta = makeMeta({ has_audio: true });

    const payload = buildSavePayload(meta as any, "audio.avi", new Uint8Array(10), 1);

    expect(payload.audioCodec).toBe(1);
  });

  it("maps has_audio=false → audioCodec=0 (none)", async () => {
    const { buildSavePayload } = await import("../src/encode");
    const meta = makeMeta({ has_audio: false });

    const payload = buildSavePayload(meta as any, "silent.avi", new Uint8Array(10), 1);

    expect(payload.audioCodec).toBe(0);
  });

  it("maps compressionMode 0 (zlib) → compression=0", async () => {
    const { buildSavePayload } = await import("../src/encode");
    const meta = makeMeta();

    const payload = buildSavePayload(meta as any, "z.avi", new Uint8Array(10), 0);

    expect(payload.compression).toBe(0);
  });

  it("maps compressionMode 1 (zstd) → compression=1", async () => {
    const { buildSavePayload } = await import("../src/encode");
    const meta = makeMeta();

    const payload = buildSavePayload(meta as any, "z.avi", new Uint8Array(10), 1);

    expect(payload.compression).toBe(1);
  });

  it("always sets pixelFormat to 0x20 (XRGB8888 — encoder output)", async () => {
    const { buildSavePayload } = await import("../src/encode");
    for (const mode of [0, 1]) {
      const payload = buildSavePayload(makeMeta() as any, "x.avi", new Uint8Array(10), mode);
      expect(payload.pixelFormat).toBe(0x20);
    }
  });

  it("strips .avi extension from fileName to create title", async () => {
    const { buildSavePayload } = await import("../src/encode");
    const meta = makeMeta();

    const cases: [string, string][] = [
      ["capture.avi", "capture"],
      ["My Video.AVI", "My Video"],
      ["test.avi.avi", "test.avi"],
      ["noext", "noext"],
    ];

    for (const [input, expected] of cases) {
      const payload = buildSavePayload(meta as any, input, new Uint8Array(10), 1);
      expect(payload.title).toBe(expected);
    }
  });

  it("sets fileSize to result.length", async () => {
    const { buildSavePayload } = await import("../src/encode");
    const meta = makeMeta();

    const payload = buildSavePayload(meta as any, "f.avi", new Uint8Array(12345), 1);

    expect(payload.fileSize).toBe(12345);
  });

  it("creates a Blob containing the encoded result bytes", async () => {
    const { buildSavePayload } = await import("../src/encode");
    const meta = makeMeta();
    const bytes = new Uint8Array([0x5A, 0x4D, 0x42, 0x43]);

    const payload = buildSavePayload(meta as any, "f.avi", bytes, 1);

    expect(payload.zmbcBlob).toBeInstanceOf(Blob);
    expect(payload.zmbcBlob.type).toBe("application/octet-stream");

    const buf = new Uint8Array(await payload.zmbcBlob.arrayBuffer());
    expect(buf).toEqual(bytes);
  });

  it("sets description to empty, tags to empty, thumbnailBlob to null, thumbnailMime to empty", async () => {
    const { buildSavePayload } = await import("../src/encode");
    const meta = makeMeta();

    const payload = buildSavePayload(meta as any, "f.avi", new Uint8Array(10), 1);

    expect(payload.description).toBe("");
    expect(payload.tags).toEqual([]);
    expect(payload.thumbnailBlob).toBeNull();
    expect(payload.thumbnailMime).toBe("");
  });

  it("handles 0 frame count and zero-size result", async () => {
    const { buildSavePayload } = await import("../src/encode");
    const meta = makeMeta({ frame_count: 0, width: 0, height: 0 });

    const payload = buildSavePayload(meta as any, "empty.avi", new Uint8Array(0), 1);

    expect(payload.frameCount).toBe(0);
    expect(payload.fileSize).toBe(0);
    expect(payload.width).toBe(0);
    expect(payload.height).toBe(0);
  });
});

// ═══════════════════════════════════════════════════════════════════════
describe("saveToCollection (real function with mocked addVideo)", () => {

  beforeEach(async () => {
    await setup();
  });

  afterEach(async () => {
    // Reset module-level state to safe defaults so no test
    // inadvertently inherits stale `result` / `metadata` / flags
    // from a previous test.
    const { __setEncodeStateForTest } = await import("../src/encode");
    __setEncodeStateForTest({
      result: null,
      metadata: null,
      fileName: "",
      compressionMode: 1,
      savedToCollection: false,
    } as any);
  });

  it("calls addVideo with the correct payload and sets savedToCollection flag", async () => {
    addVideo.mockResolvedValue({ id: "abc", addedAt: "2026-01-01T00:00:00Z" });
    const { saveToCollection, __setEncodeStateForTest, __getSavedToCollectionForTest } =
      await import("../src/encode");

    const bytes = new Uint8Array(9999);
    const saveBtn = elements["save-to-collection-btn"];
    const saveStatus = elements["save-status"];

    __setEncodeStateForTest({
      metadata: makeMeta({
        width: 800, height: 600, frame_count: 250,
        fps_num: 50, fps_den: 1, has_audio: true,
      }) as any,
      fileName: "demo.avi",
      result: bytes,
      compressionMode: 0,
      savedToCollection: false,
    } as any);

    await saveToCollection();

    expect(addVideo).toHaveBeenCalledTimes(1);
    expect(addVideo).toHaveBeenCalledWith(
      expect.objectContaining({
        title: "demo",
        width: 800,
        height: 600,
        frameCount: 250,
        framerateNum: 50,
        framerateDen: 1,
        audioCodec: 1,
        compression: 0,
        pixelFormat: 0x20,
        fileSize: 9999,
      }),
    );

    // State flag should be set.
    expect(__getSavedToCollectionForTest()).toBe(true);

    // DOM updates: button disabled, status shown.
    expect(saveBtn.disabled).toBe(true);
    expect(saveStatus.hidden).toBe(false);
    expect(saveStatus.textContent).toContain("Saved \"demo\"");
  });

  it("returns early when result is null (first guard)", async () => {
    const { saveToCollection, __setEncodeStateForTest } = await import("../src/encode");

    __setEncodeStateForTest({
      metadata: makeMeta() as any,
      fileName: "test.avi",
      result: null,
      compressionMode: 1,
      savedToCollection: false,
    } as any);

    await saveToCollection();

    expect(addVideo).not.toHaveBeenCalled();
  });

  it("returns early when savedToCollection is already true (second guard)", async () => {
    const { saveToCollection, __setEncodeStateForTest } = await import("../src/encode");

    __setEncodeStateForTest({
      metadata: makeMeta() as any,
      fileName: "test.avi",
      result: new Uint8Array(100),
      compressionMode: 1,
      savedToCollection: true,
    } as any);

    await saveToCollection();

    // Guard should prevent duplicate save.
    expect(addVideo).not.toHaveBeenCalled();
  });

  it("shows error status and re-enables button when addVideo fails", async () => {
    addVideo.mockRejectedValue(new Error("Storage quota exceeded"));
    const { saveToCollection, __setEncodeStateForTest, __getSavedToCollectionForTest } =
      await import("../src/encode");

    const saveBtn = elements["save-to-collection-btn"];
    const saveStatus = elements["save-status"];

    __setEncodeStateForTest({
      metadata: makeMeta() as any,
      fileName: "err.avi",
      result: new Uint8Array(10),
      compressionMode: 1,
      savedToCollection: false,
    } as any);

    await saveToCollection();

    expect(addVideo).toHaveBeenCalledTimes(1);

    // Flag should NOT be set on error.
    expect(__getSavedToCollectionForTest()).toBe(false);

    // DOM: button re-enabled, error status visible.
    expect(saveBtn.disabled).toBe(false);
    expect(saveStatus.hidden).toBe(false);
    expect(saveStatus.textContent).toContain("Failed to save");
    expect(saveStatus.textContent).toContain("Storage quota exceeded");
  });

  it("updates button text to Saving… during the save", async () => {
    // Use a deferred promise so we can check the intermediate state.
    let resolveAdd: (v: any) => void;
    addVideo.mockReturnValue(new Promise((r) => { resolveAdd = r; }));

    const { saveToCollection, __setEncodeStateForTest, __getSavedToCollectionForTest } =
      await import("../src/encode");

    const saveBtn = elements["save-to-collection-btn"];

    __setEncodeStateForTest({
      metadata: makeMeta() as any,
      fileName: "loading.avi",
      result: new Uint8Array(100),
      compressionMode: 1,
      savedToCollection: false,
    } as any);

    const savePromise = saveToCollection();

    // While the save is in-flight, the button should say "Saving…".
    expect(saveBtn._downloadText.textContent).toBe("Saving…");
    expect(saveBtn.disabled).toBe(true);

    resolveAdd!({ id: "abc", addedAt: "2026-01-01T00:00:00Z" });
    await savePromise;

    // After success, flag is set.
    expect(__getSavedToCollectionForTest()).toBe(true);
  });
});

// ═══════════════════════════════════════════════════════════════════════
describe("savedToCollection state flag", () => {

  it("defaults to false and can be toggled via helpers", async () => {
    const { __setEncodeStateForTest, __getSavedToCollectionForTest } = await import("../src/encode");

    __setEncodeStateForTest({ savedToCollection: false } as any);
    expect(__getSavedToCollectionForTest()).toBe(false);

    __setEncodeStateForTest({ savedToCollection: true } as any);
    expect(__getSavedToCollectionForTest()).toBe(true);

    // Reset for other tests.
    __setEncodeStateForTest({ savedToCollection: false } as any);
  });

  it("transitions from false to true after a successful save", async () => {
    await setup();
    addVideo.mockResolvedValue({ id: "x", addedAt: "2026-01-01T00:00:00Z" });

    const { saveToCollection, __setEncodeStateForTest, __getSavedToCollectionForTest } =
      await import("../src/encode");

    __setEncodeStateForTest({
      metadata: makeMeta() as any,
      fileName: "flag.avi",
      result: new Uint8Array(50),
      compressionMode: 1,
      savedToCollection: false,
    } as any);

    expect(__getSavedToCollectionForTest()).toBe(false);

    await saveToCollection();

    expect(__getSavedToCollectionForTest()).toBe(true);

    // Reset.
    __setEncodeStateForTest({ savedToCollection: false } as any);
  });

  it("stays false after a failed save", async () => {
    await setup();
    addVideo.mockRejectedValue(new Error("fail"));

    const { saveToCollection, __setEncodeStateForTest, __getSavedToCollectionForTest } =
      await import("../src/encode");

    __setEncodeStateForTest({
      metadata: makeMeta() as any,
      fileName: "fail.avi",
      result: new Uint8Array(50),
      compressionMode: 1,
      savedToCollection: false,
    } as any);

    await saveToCollection();

    expect(__getSavedToCollectionForTest()).toBe(false);
  });
});
