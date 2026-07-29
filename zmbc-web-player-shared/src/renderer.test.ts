/**
 * @vitest-environment jsdom
 *
 * Unit tests for the Renderer class — viewport pinning for multi-res
 * files, defensive fallback when `setViewport()` isn't called, and
 * resize behavior.
 *
 * WebGL2 is not available in jsdom, so we mock the entire
 * WebGL2RenderingContext. The mock covers only what the Renderer
 * constructor and its `uploadFrame` / `resize` methods actually call.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Renderer } from "./renderer";

// ── Mock WebGL2 rendering context ─────────────────────────────────────
// jsdom has no WebGL support, so we provide a minimal mock that
// satisfies the Renderer constructor's GL calls. All methods are
// vi.fn() spies so tests can assert call counts if needed.

function createMockGL() {
  return {
    // ── Constants ──
    VERTEX_SHADER: 0x8B31,
    FRAGMENT_SHADER: 0x8B30,
    COMPILE_STATUS: 0x8B81,
    LINK_STATUS: 0x8B82,
    TEXTURE_2D: 0x0DE1,
    TEXTURE_MIN_FILTER: 0x2801,
    TEXTURE_MAG_FILTER: 0x2600,
    NEAREST: 0x2600,
    CLAMP_TO_EDGE: 0x812F,
    TEXTURE_WRAP_S: 0x2802,
    TEXTURE_WRAP_T: 0x2803,
    RGBA8: 0x8058,
    RGBA: 0x1908,
    UNSIGNED_BYTE: 0x1401,
    STATIC_DRAW: 0x88E4,
    FLOAT: 0x1406,
    TRIANGLES: 0x0004,
    FRAMEBUFFER: 0x8D40,
    TEXTURE0: 0x84C0,

    // ── Shader / program methods ──
    createShader: vi.fn(() => ({})),
    shaderSource: vi.fn(),
    compileShader: vi.fn(),
    getShaderParameter: vi.fn(() => true),
    getShaderInfoLog: vi.fn(() => ""),
    createProgram: vi.fn(() => ({})),
    attachShader: vi.fn(),
    linkProgram: vi.fn(),
    getProgramParameter: vi.fn(() => true),
    getProgramInfoLog: vi.fn(() => ""),

    // ── Buffer / VAO methods ──
    createVertexArray: vi.fn(() => ({})),
    bindVertexArray: vi.fn(),
    createBuffer: vi.fn(() => ({})),
    bindBuffer: vi.fn(),
    bufferData: vi.fn(),
    enableVertexAttribArray: vi.fn(),
    vertexAttribPointer: vi.fn(),
    getAttribLocation: vi.fn(() => 0),

    // ── Texture methods ──
    getUniformLocation: vi.fn(() => ({})),
    createTexture: vi.fn(() => ({})),
    bindTexture: vi.fn(),
    texParameteri: vi.fn(),
    activeTexture: vi.fn(),
    texImage2D: vi.fn(),
    uniform1i: vi.fn(),

    // ── Draw methods ──
    useProgram: vi.fn(),
    viewport: vi.fn(),
    bindFramebuffer: vi.fn(),
    drawArrays: vi.fn(),
  };
}

// ── Polyfill getContext for webgl2 ────────────────────────────────────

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

// ── Helpers ───────────────────────────────────────────────────────────

function makePixels(width: number, height: number): Uint8Array {
  return new Uint8Array(width * height * 4);
}

/**
 * Stub a canvas's parentElement with known dimensions so resize()
 * produces deterministic results.
 */
function stubParent(
  canvas: HTMLCanvasElement,
  clientWidth: number,
  clientHeight: number,
): void {
  Object.defineProperty(canvas, "parentElement", {
    value: {
      clientWidth,
      clientHeight,
    },
    configurable: true,
  });
}

// ═══════════════════════════════════════════════════════════════════════
// Renderer — setViewport & viewport pinning
// ═══════════════════════════════════════════════════════════════════════

describe("Renderer", () => {
  let canvas: HTMLCanvasElement;
  let mockGL: any;

  beforeEach(() => {
    // Fresh mock GL for each test
    mockGL = createMockGL();
    installMockGL(mockGL);

    // Create a real HTMLCanvasElement; the getContext stub returns mockGL
    canvas = document.createElement("canvas");
    // Default parent: 1920×1080 viewport
    stubParent(canvas, 1920, 1080);

    // jsdom default innerHeight is 768; override to a known value so
    // resize() math is deterministic: 1080 × 0.75 = 810 > 768 × 0.75 = 576
    // We'll just rely on parent.clientHeight for the main cases.
    vi.stubGlobal("innerHeight", 1080);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    restoreGetContext();
  });

  // ── setViewport ────────────────────────────────────────────────────

  it("setViewport sets canvas to viewport dimensions with integer scale", () => {
    const renderer = new Renderer(canvas);
    // 800×600 viewport in a 1920×1080 parent.
    // resize() uses:  maxH = min(parent.clientHeight, innerHeight * 0.75)
    //   = min(1080, 1080 * 0.75) = min(1080, 810) = 810
    //   scale = floor(min(1920/800, 810/600)) = floor(min(2.4, 1.35)) = 1
    //   canvas = 800×600
    renderer.setViewport(800, 600);
    expect(canvas.width).toBe(800);
    expect(canvas.height).toBe(600);
    expect(canvas.style.width).toBe("800px");
    expect(canvas.style.height).toBe("600px");
  });

  it("setViewport applies integer upscaling when parent is large enough", () => {
    const renderer = new Renderer(canvas);
    // 320×240 viewport in a 1920×1080 parent.
    //   maxH = min(1080, 1080 * 0.75) = 810
    //   scale = floor(min(1920/320, 810/240)) = floor(min(6, 3.375)) = 3
    //   canvas = 960×720
    renderer.setViewport(320, 240);
    expect(canvas.width).toBe(960);
    expect(canvas.height).toBe(720);
  });

  // ── uploadFrame with setViewport ───────────────────────────────────

  it("uploadFrame keeps viewport at setViewport dimensions across multiple calls with different frame sizes", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(800, 600);

    // Upload a 400×300 frame — viewport should stay at 800×600
    renderer.uploadFrame(makePixels(400, 300), 400, 300);
    expect(canvas.width).toBe(800);
    expect(canvas.height).toBe(600);
    // Upload should have used the frame's dimensions for texImage2D
    expect(mockGL.texImage2D).toHaveBeenLastCalledWith(
      expect.any(Number), // TEXTURE_2D
      0,                  // level
      expect.any(Number), // RGBA8
      400,                // width ← frame dims, not viewport
      300,                // height ← frame dims
      expect.any(Number), // border
      expect.any(Number), // RGBA
      expect.any(Number), // UNSIGNED_BYTE
      expect.any(Uint8Array),
    );

    // Upload a 320×200 frame — viewport still at 800×600
    renderer.uploadFrame(makePixels(320, 200), 320, 200);
    expect(canvas.width).toBe(800);
    expect(canvas.height).toBe(600);
    expect(mockGL.texImage2D).toHaveBeenLastCalledWith(
      expect.any(Number),
      0,
      expect.any(Number),
      320,
      200,
      expect.any(Number),
      expect.any(Number),
      expect.any(Number),
      expect.any(Uint8Array),
    );

    // Upload a frame larger than the viewport (e.g. 1600×1200) —
    // viewport still at 800×600, texture updated to 1600×1200
    renderer.uploadFrame(makePixels(1600, 1200), 1600, 1200);
    expect(canvas.width).toBe(800);
    expect(canvas.height).toBe(600);
    expect(mockGL.texImage2D).toHaveBeenLastCalledWith(
      expect.any(Number),
      0,
      expect.any(Number),
      1600,
      1200,
      expect.any(Number),
      expect.any(Number),
      expect.any(Number),
      expect.any(Uint8Array),
    );
  });

  it("uploadFrame does not change canvas width/height after setViewport — resizes only the texture", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(640, 480);

    // Record canvas size after setViewport
    const w = canvas.width;
    const h = canvas.height;

    // uploadFrame with wildly different dimensions
    renderer.uploadFrame(makePixels(16, 16), 16, 16);
    expect(canvas.width).toBe(w);
    expect(canvas.height).toBe(h);

    renderer.uploadFrame(makePixels(1280, 720), 1280, 720);
    expect(canvas.width).toBe(w);
    expect(canvas.height).toBe(h);
  });

  // ── uploadFrame fallback (setViewport never called) ────────────────

  it("uploadFrame fallback sets viewport from first frame dimensions when setViewport not called", () => {
    const renderer = new Renderer(canvas);

    // No setViewport() call — first uploadFrame should pin to frame dims
    renderer.uploadFrame(makePixels(640, 480), 640, 480);
    // Check videoW/videoH directly (canvas gets auto-resized by draw())
    expect((renderer as any).videoW).toBe(640);
    expect((renderer as any).videoH).toBe(480);
    expect((renderer as any)._texW).toBe(640);
    expect((renderer as any)._texH).toBe(480);

    // Second upload with different dimensions — videoW/H stay at 640×480,
    // only the texture dimensions are updated
    renderer.uploadFrame(makePixels(320, 200), 320, 200);
    expect((renderer as any).videoW).toBe(640);
    expect((renderer as any).videoH).toBe(480);
    expect((renderer as any)._texW).toBe(320);
    expect((renderer as any)._texH).toBe(200);
    expect(mockGL.texImage2D).toHaveBeenLastCalledWith(
      expect.any(Number),
      0,
      expect.any(Number),
      320,
      200,
      expect.any(Number),
      expect.any(Number),
      expect.any(Number),
      expect.any(Uint8Array),
    );
  });

  it("uploadFrame fallback triggers only once — subsequent calls don't overrride viewport", () => {
    const renderer = new Renderer(canvas);

    // First upload: small frame
    renderer.uploadFrame(makePixels(160, 120), 160, 120);
    expect((renderer as any).videoW).toBe(160);
    expect((renderer as any).videoH).toBe(120);

    // Second upload: much larger frame — videoW/H stay at 160×120
    renderer.uploadFrame(makePixels(2560, 1440), 2560, 1440);
    expect((renderer as any).videoW).toBe(160);
    expect((renderer as any).videoH).toBe(120);
    // Texture dimensions should reflect the new frame
    expect((renderer as any)._texW).toBe(2560);
    expect((renderer as any)._texH).toBe(1440);
  });

  // ── resize ─────────────────────────────────────────────────────────

  it("resize uses setViewport dimensions and recalculates integer scale", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(320, 200);
    // With parent 1920×1080, innerHeight=1080:
    //   maxH = min(1080, 1080 * 0.75) = min(1080, 810) = 810
    //   scale = floor(min(1920/320, 810/200)) = floor(min(6, 4.05)) = 4
    //   canvas = 1280×800
    expect(canvas.width).toBe(1280);
    expect(canvas.height).toBe(800);

    // Shrink the parent viewport
    stubParent(canvas, 640, 480);
    renderer.resize();
    //   maxH = min(480, 810) = 480
    //   scale = floor(min(640/320, 480/200)) = floor(min(2, 2.4)) = 2
    //   canvas = 640×400
    expect(canvas.width).toBe(640);
    expect(canvas.height).toBe(400);
  });

  it("resize returns early when setViewport has not been called", () => {
    const renderer = new Renderer(canvas);
    // videoW = 0, videoH = 0 → resize returns immediately
    const w = canvas.width;
    const h = canvas.height;
    renderer.resize();
    // Canvas dimensions should be unchanged (jsdom default canvas size)
    expect(canvas.width).toBe(w);
    expect(canvas.height).toBe(h);
  });

  // ── Constructor ────────────────────────────────────────────────────

  it("constructor throws when WebGL2 is unavailable", () => {
    // Temporarily return null for webgl2
    HTMLCanvasElement.prototype.getContext = vi.fn(() => null);
    expect(() => new Renderer(canvas)).toThrow("WebGL2 not available");
    restoreGetContext();
  });

  it("constructor compiles shader programs and creates GL resources", () => {
    const renderer = new Renderer(canvas);
    expect(renderer).toBeInstanceOf(Renderer);

    // Should have created shaders
    expect(mockGL.createShader).toHaveBeenCalled();
    expect(mockGL.shaderSource).toHaveBeenCalled();
    expect(mockGL.compileShader).toHaveBeenCalled();
    expect(mockGL.createProgram).toHaveBeenCalled();

    // Should have created VAO and buffers
    expect(mockGL.createVertexArray).toHaveBeenCalled();
    expect(mockGL.createBuffer).toHaveBeenCalledTimes(2); // pos + tex
    expect(mockGL.bufferData).toHaveBeenCalledTimes(2);

    // Should have created the video texture
    expect(mockGL.createTexture).toHaveBeenCalled();
    expect(mockGL.texParameteri).toHaveBeenCalled();
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Edge cases: defensive clamp in uploadFrame
// ═══════════════════════════════════════════════════════════════════════

describe("Renderer uploadFrame defensive clamp", () => {
  let canvas: HTMLCanvasElement;
  let mockGL: any;
  let warnSpy: any;

  beforeEach(() => {
    mockGL = createMockGL();
    installMockGL(mockGL);
    canvas = document.createElement("canvas");
    stubParent(canvas, 1920, 1080);
    vi.stubGlobal("innerHeight", 1080);
    warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    restoreGetContext();
  });

  it("clamps upload height when pixel buffer is undersized", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(800, 600);

    // Provide a buffer big enough for 800×200 but claim it's 800×600
    const undersized = new Uint8Array(800 * 200 * 4);
    renderer.uploadFrame(undersized, 800, 600);

    // Should have clamped the height to 200
    expect(mockGL.texImage2D).toHaveBeenLastCalledWith(
      expect.any(Number),
      0,
      expect.any(Number),
      800,  // width unchanged
      200,  // height clamped
      expect.any(Number),
      expect.any(Number),
      expect.any(Number),
      undersized,
    );
    expect(warnSpy).toHaveBeenCalledWith(
      expect.stringContaining("undersized"),
    );
  });

  it("skips frame when pixel buffer can't fill even one row", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(800, 600);

    // Buffer too small for even one full row of 800×4 = 3200 bytes
    const tiny = new Uint8Array(100);
    renderer.uploadFrame(tiny, 800, 600);

    // texImage2D should NOT have been called (frame is skipped)
    // The last call should be from the constructor's texture setup
    const texImageCalls = mockGL.texImage2D.mock.calls.filter(
      (call: any[]) => call[0] === 0x0DE1, // TEXTURE_2D constant
    );
    // Only the constructor's initial calls (none actually — constructor
    // doesn't call texImage2D, only uploadFrame does)
    expect(texImageCalls.length).toBe(0);
    expect(warnSpy).toHaveBeenCalledWith(
      expect.stringContaining("too small"),
    );
  });

  it("passes through normally-sized buffers without clamping", { timeout: 20000 }, () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(800, 600);

    const pixels = makePixels(800, 600);
    renderer.uploadFrame(pixels, 800, 600);

    expect(mockGL.texImage2D).toHaveBeenLastCalledWith(
      expect.any(Number),
      0,
      expect.any(Number),
      800,
      600,
      expect.any(Number),
      expect.any(Number),
      expect.any(Number),
      pixels,
    );
    expect(warnSpy).not.toHaveBeenCalled();
  });
});
