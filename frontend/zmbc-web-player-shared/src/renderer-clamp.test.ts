/**
 * @vitest-environment jsdom
 *
 * Isolated tests for Renderer uploadFrame's defensive buffer-size
 * validation. These tests run in their own file because vitest 4.x
 * accumulates GC pressure across tests in the same file — the ~10
 * preceding renderer tests allocate large Uint8Array pixel buffers,
 * and the clamp tests slow down to 3–12s when they follow. In
 * isolation each clamp test finishes in ~50ms.
 *
 * See docs/PERF.md (Memory baselines, test methodology) for more context.
 *
 * NOTE: The first test in this file (~6s) runs slower than the others
 * (~5ms) because vitest 4.x's jsdom environment re-initialization
 * between test files incurs a warmup penalty. In isolation (single
 * file + single describe block) the same test finishes in ~50ms.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Renderer } from "./renderer";

// ── Shared mock GL ──────────────────────────────────────────────────

function createMockGL() {
  return {
    VERTEX_SHADER: 0x8B31, FRAGMENT_SHADER: 0x8B30,
    COMPILE_STATUS: 0x8B81, LINK_STATUS: 0x8B82,
    TEXTURE_2D: 0x0DE1, TEXTURE_MIN_FILTER: 0x2801,
    TEXTURE_MAG_FILTER: 0x2600, NEAREST: 0x2600,
    CLAMP_TO_EDGE: 0x812F, TEXTURE_WRAP_S: 0x2802,
    TEXTURE_WRAP_T: 0x2803, RGBA8: 0x8058, RGBA: 0x1908,
    UNSIGNED_BYTE: 0x1401, STATIC_DRAW: 0x88E4,
    FLOAT: 0x1406, TRIANGLES: 0x0004,
    FRAMEBUFFER: 0x8D40, TEXTURE0: 0x84C0,

    createShader: vi.fn(() => ({})),
    shaderSource: vi.fn(), compileShader: vi.fn(),
    getShaderParameter: vi.fn(() => true),
    getShaderInfoLog: vi.fn(() => ""),
    createProgram: vi.fn(() => ({})),
    attachShader: vi.fn(), linkProgram: vi.fn(),
    getProgramParameter: vi.fn(() => true),
    getProgramInfoLog: vi.fn(() => ""),
    deleteShader: vi.fn(),
    deleteProgram: vi.fn(),
    createVertexArray: vi.fn(() => ({})),
    bindVertexArray: vi.fn(),
    createBuffer: vi.fn(() => ({})),
    bindBuffer: vi.fn(), bufferData: vi.fn(),
    enableVertexAttribArray: vi.fn(),
    vertexAttribPointer: vi.fn(),
    getAttribLocation: vi.fn(() => 0),
    getUniformLocation: vi.fn(() => ({})),
    createTexture: vi.fn(() => ({})),
    bindTexture: vi.fn(), texParameteri: vi.fn(),
    activeTexture: vi.fn(), texImage2D: vi.fn(), texSubImage2D: vi.fn(),
    uniform1i: vi.fn(), uniform2f: vi.fn(),
    uniform1f: vi.fn(),
    uniform3f: vi.fn(),
    uniform4f: vi.fn(), useProgram: vi.fn(),
    viewport: vi.fn(), bindFramebuffer: vi.fn(),
    drawArrays: vi.fn(),
  };
}

// ── Polyfill getContext for webgl2 ──────────────────────────────────

const ORIG_GET_CONTEXT = HTMLCanvasElement.prototype.getContext;

function installMockGL(mockGL: any): void {
  HTMLCanvasElement.prototype.getContext = function (
    type: string,
    ...args: any[]
  ): any {
    if (type === "webgl2") return mockGL;
    return ORIG_GET_CONTEXT?.call(this, type, ...args) ?? null;
  };
}

function restoreGetContext(): void {
  HTMLCanvasElement.prototype.getContext = ORIG_GET_CONTEXT;
}

// ── Helpers ─────────────────────────────────────────────────────────

function makePixels(width: number, height: number): Uint8Array {
  return new Uint8Array(width * height * 4);
}

function stubParent(
  canvas: HTMLCanvasElement,
  clientWidth: number,
  clientHeight: number,
): void {
  Object.defineProperty(canvas, "parentElement", {
    value: { clientWidth, clientHeight },
    configurable: true,
  });
}

// ═══════════════════════════════════════════════════════════════════════
// Renderer — uploadFrame defensive clamp (edge cases)
// ═══════════════════════════════════════════════════════════════════════

describe("Renderer — uploadFrame defensive clamp", () => {
  let canvas: HTMLCanvasElement;
  let mockGL: any;

  beforeEach(() => {
    mockGL = createMockGL();
    installMockGL(mockGL);
    canvas = document.createElement("canvas");
    stubParent(canvas, 1920, 1080);
    vi.stubGlobal("innerHeight", 1080);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    restoreGetContext();
  });

  it("clamps upload height when pixel buffer is undersized", { timeout: 15000 }, () => {
    const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});

    const renderer = new Renderer(canvas);
    renderer.setViewport(800, 600);
    const undersized = new Uint8Array(800 * 200 * 4);
    renderer.uploadFrame(undersized, 800, 600);

    expect(mockGL.texImage2D).toHaveBeenLastCalledWith(
      expect.any(Number), 0, expect.any(Number),
      800, 200,  // height clamped
      expect.any(Number), expect.any(Number),
      expect.any(Number), undersized,
    );
    expect(warnSpy).toHaveBeenCalledWith(
      expect.stringContaining("undersized"),
    );
    warnSpy.mockRestore();
  });

  it("skips frame when pixel buffer can't fill even one row", () => {
    const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});

    const renderer = new Renderer(canvas);
    renderer.setViewport(800, 600);
    const tiny = new Uint8Array(100);
    renderer.uploadFrame(tiny, 800, 600);

    const texImageCalls = mockGL.texImage2D.mock.calls.filter(
      (call: any[]) => call[0] === 0x0DE1,
    );
    expect(texImageCalls.length).toBe(0);
    expect(warnSpy).toHaveBeenCalledWith(
      expect.stringContaining("too small"),
    );
    warnSpy.mockRestore();
  });

  it("passes through normally-sized buffers without clamping", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(800, 600);
    renderer.uploadFrame(makePixels(800, 600), 800, 600);

    expect(mockGL.texImage2D).toHaveBeenLastCalledWith(
      expect.any(Number), 0, expect.any(Number),
      800, 600,
      expect.any(Number), expect.any(Number),
      expect.any(Number), expect.any(Uint8Array),
    );
  });
});

describe("Renderer — followFrameSize (multi-mode files)", () => {
  let canvas: HTMLCanvasElement;
  let mockGL: any;

  beforeEach(() => {
    mockGL = createMockGL();
    installMockGL(mockGL);
    canvas = document.createElement("canvas");
    stubParent(canvas, 1920, 1080);
    vi.stubGlobal("innerHeight", 1080);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    restoreGetContext();
  });

  it("keeps the pinned viewport by default", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(640, 480);
    const before = canvas.style.height;
    renderer.uploadFrame(makePixels(160, 120), 160, 120);
    expect(canvas.style.height).toBe(before);
  });

  it("follows each frame's size and pixel aspect when on", () => {
    const renderer = new Renderer(canvas);
    renderer.followFrameSize = true;
    renderer.framePixelAspect = (_w, h) => (h === 200 ? 1.2 : 1);
    renderer.setViewport(640, 480);
    const seen: Array<[number, number]> = [];
    renderer.onFrameSizeChange = (w, h) => seen.push([w, h]);
    renderer.uploadFrame(makePixels(320, 200), 320, 200);
    expect(seen).toEqual([[320, 200]]);
    expect(renderer.pixelAspectRatio).toBe(1.2);
    const small = { w: canvas.style.width, h: canvas.style.height };
    renderer.uploadFrame(makePixels(640, 480), 640, 480);
    expect(renderer.pixelAspectRatio).toBe(1);
    // Both modes are shown as a 4:3 picture (each at its own aspect).
    expect(parseFloat(canvas.style.width) / parseFloat(canvas.style.height)).toBeCloseTo(4 / 3, 2);
    expect(parseFloat(small.w) / parseFloat(small.h)).toBeCloseTo(4 / 3, 2);
  });
});
