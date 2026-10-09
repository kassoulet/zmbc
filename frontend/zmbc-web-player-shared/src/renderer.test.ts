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
    COLOR_ATTACHMENT0: 0x8CE0,
    FRAMEBUFFER_COMPLETE: 0x8CD5,
    TEXTURE0: 0x84C0,
    TEXTURE1: 0x84C1,
    LINEAR: 0x2601,

    // ── Shader / program methods ──
    createShader: vi.fn(() => ({})),
    shaderSource: vi.fn(),
    compileShader: vi.fn(),
    getShaderParameter: vi.fn(() => true),
    getShaderInfoLog: vi.fn(() => ""),
    createProgram: vi.fn(() => ({})),
    attachShader: vi.fn(), linkProgram: vi.fn(),
    getProgramParameter: vi.fn(() => true),
    getProgramInfoLog: vi.fn(() => ""),
    deleteShader: vi.fn(),
    deleteProgram: vi.fn(),

    // ── Buffer / VAO methods ──
    createVertexArray: vi.fn(() => ({})),
    bindVertexArray: vi.fn(),
    createBuffer: vi.fn(() => ({})),
    bindBuffer: vi.fn(), bufferData: vi.fn(),
    deleteBuffer: vi.fn(),
    deleteVertexArray: vi.fn(),
    deleteTexture: vi.fn(),
    getExtension: vi.fn(() => ({ loseContext: vi.fn() })),
    enableVertexAttribArray: vi.fn(),
    vertexAttribPointer: vi.fn(),
    getAttribLocation: vi.fn(() => 0),

    // ── Texture methods ──
    getUniformLocation: vi.fn(() => ({})),
    createTexture: vi.fn(() => ({})),
    bindTexture: vi.fn(),
    texParameteri: vi.fn(),
    activeTexture: vi.fn(),
    texImage2D: vi.fn(), texSubImage2D: vi.fn(),
    uniform1i: vi.fn(),
    uniform2f: vi.fn(),
    uniform1f: vi.fn(),
    uniform3f: vi.fn(),
    uniform4f: vi.fn(),

    // ── Framebuffer methods (scaling + CRT intermediate pass) ──
    createFramebuffer: vi.fn(() => ({})),
    deleteFramebuffer: vi.fn(),
    framebufferTexture2D: vi.fn(),
    checkFramebufferStatus: vi.fn(() => 0x8CD5 /* FRAMEBUFFER_COMPLETE */),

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

/**
 * Stub a canvas's parent as a REAL element carrying padding, so
 * `getComputedStyle` returns it. `stubParent` above uses a plain object,
 * which `getComputedStyle` rejects — fine for tests that don't care about
 * padding, useless for the ones that do.
 *
 * jsdom performs no layout, so `clientWidth`/`clientHeight` are defined
 * explicitly. Both INCLUDE padding, exactly as a browser reports them.
 */
function stubPaddedParent(
  canvas: HTMLCanvasElement,
  clientWidth: number,
  clientHeight: number,
  padding: number,
): void {
  const parent = document.createElement("div");
  parent.style.padding = `${padding}px`;
  Object.defineProperty(parent, "clientWidth", { value: clientWidth, configurable: true });
  Object.defineProperty(parent, "clientHeight", { value: clientHeight, configurable: true });
  parent.appendChild(canvas);
  document.body.appendChild(parent);
}

// ═══════════════════════════════════════════════════════════════════════
// Renderer — canvas must fit its parent's CONTENT box
// ═══════════════════════════════════════════════════════════════════════
//
// The invariant: the renderer sets the CSS box and the backing store to the
// same pixel count, so the browser never resamples the canvas. That only
// holds while the canvas actually FITS — a canvas larger than the content
// box is shrunk by the flex layout, which reintroduces a fractional CSS box
// over an integer buffer and, under `image-rendering: pixelated`, a
// non-integer nearest resample: uneven pixel columns and moiré.
//
// `clientWidth`/`clientHeight` include padding, so sizing from them
// overstated the available room by `2 × padding` on each axis.

describe("Renderer canvas fits the parent content box", () => {
  let canvas: HTMLCanvasElement;
  let mockGL: any;

  beforeEach(() => {
    mockGL = createMockGL();
    installMockGL(mockGL);
    canvas = document.createElement("canvas");
    vi.stubGlobal("innerWidth", 1920);
    vi.stubGlobal("innerHeight", 1080);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    restoreGetContext();
    document.body.innerHTML = "";
  });

  it("two-pass never exceeds the content box of a padded parent", () => {
    // 1920×1080 reported, 16px padding ⇒ content box 1888×1048.
    stubPaddedParent(canvas, 1920, 1080, 16);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "two-pass";
    renderer.setViewport(800, 600);

    // Sizing from clientHeight (1080) gave h = 1080 > 1048 — the flex layout
    // then shrank it and the browser resampled the whole picture.
    expect(canvas.height).toBeLessThanOrEqual(1048);
    expect(canvas.width).toBeLessThanOrEqual(1888);
  });

  it("padding mode never exceeds the content box of a padded parent", () => {
    // Width-bound case: 1920/640 = 3.0 exactly, but the content box is only
    // 1888 wide ⇒ 2.95, so the honest integer scale is 2, not 3.
    stubPaddedParent(canvas, 1920, 1080, 16);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "padding";
    renderer.setViewport(640, 100);

    expect(canvas.width).toBeLessThanOrEqual(1888);
    expect(canvas.height).toBeLessThanOrEqual(1048);
  });

  it("keeps the CSS box and the backing store identical, so nothing resamples", () => {
    stubPaddedParent(canvas, 1920, 1080, 16);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "two-pass";
    renderer.setViewport(800, 600);

    expect(canvas.style.width).toBe(`${canvas.width}px`);
    expect(canvas.style.height).toBe(`${canvas.height}px`);
  });

  it("an unpadded parent is unaffected — the fit still uses the full box", () => {
    stubPaddedParent(canvas, 1600, 1000, 0);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "two-pass";
    renderer.setViewport(800, 600);

    // scale = min(1600/800, 1000/600) = 1.666… ⇒ 1333×1000, filling the box.
    expect(canvas.height).toBe(1000);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Renderer — the integer scale must be integer in DEVICE pixels
// ═══════════════════════════════════════════════════════════════════════
//
// Matching the CSS box to the backing store (above) stops the flex layout
// resampling the canvas, but CSS pixels are one step short of the glass. At
// 125% zoom or display scaling the compositor scales the canvas by 1.25 on
// its way to the screen, and `image-rendering: pixelated` makes that NEAREST.
//
// Measured from a real 384×272 file at 125%: the renderer produced a correct
// integer 2× canvas (768×544) and the screen showed 960×680 — an effective
// 2.5×, with source rows 3, 2, 3, 2 device rows tall and visible moiré on
// dithered content. So the fit runs in device pixels and the CSS box is the
// quotient.

describe("Renderer honours devicePixelRatio", () => {
  let canvas: HTMLCanvasElement;
  let mockGL: any;

  beforeEach(() => {
    mockGL = createMockGL();
    installMockGL(mockGL);
    canvas = document.createElement("canvas");
    vi.stubGlobal("innerWidth", 1920);
    vi.stubGlobal("innerHeight", 1080);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    restoreGetContext();
    document.body.innerHTML = "";
  });

  it("the CSS box times DPR equals the backing store, so nothing resamples", () => {
    // The reproduced case: 768×544 CSS content box at DPR 1.25 = 960×680
    // device pixels, showing a 384×272 video.
    vi.stubGlobal("devicePixelRatio", 1.25);
    stubPaddedParent(canvas, 768 + 32, 544 + 32, 16);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "padding";
    renderer.setViewport(384, 272);

    expect(parseFloat(canvas.style.width) * 1.25).toBeCloseTo(canvas.width, 6);
    expect(parseFloat(canvas.style.height) * 1.25).toBeCloseTo(canvas.height, 6);
  });

  it("padding mode magnifies by a whole number of DEVICE pixels", () => {
    vi.stubGlobal("devicePixelRatio", 1.25);
    stubPaddedParent(canvas, 768 + 32, 544 + 32, 16);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "padding";
    renderer.setViewport(384, 272);

    // What the eye actually gets is (CSS box × DPR) / source, NOT
    // backing/source — the pre-fix backing store was already a clean 768 =
    // 384×2; the 2.5 appeared only after the compositor scaled the 768px CSS
    // box by 1.25. Assert the on-screen magnification, or this passes on the
    // very code it is meant to catch.
    const onScreenX = (parseFloat(canvas.style.width) * 1.25) / 384;
    const onScreenY = (parseFloat(canvas.style.height) * 1.25) / 272;
    expect(onScreenX).toBeCloseTo(Math.round(onScreenX), 6);
    expect(onScreenY).toBeCloseTo(Math.round(onScreenY), 6);
  });

  it("device pixels can afford a larger integer scale than CSS pixels", () => {
    // 768×544 CSS ⇒ floor(min(2.4, 2.72)) = 2. But 960×680 device
    // ⇒ floor(min(3.0, 3.4)) = 3, a sharper picture in the same physical box.
    vi.stubGlobal("devicePixelRatio", 1.25);
    stubPaddedParent(canvas, 768 + 32, 544 + 32, 16);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "padding";
    renderer.setViewport(320, 200);

    expect(canvas.width).toBe(960);
    expect(canvas.height).toBe(600);
  });

  it("at DPR 1 the CSS box still equals the backing store exactly", () => {
    vi.stubGlobal("devicePixelRatio", 1);
    stubPaddedParent(canvas, 1920, 1080, 16);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "two-pass";
    renderer.setViewport(800, 600);

    expect(canvas.style.width).toBe(`${canvas.width}px`);
    expect(canvas.style.height).toBe(`${canvas.height}px`);
  });
});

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

    // jsdom defaults (1024×768) are smaller than the mocked parent; the
    // renderer caps fill-mode sizes at the window as defense-in-depth, so
    // stub BOTH dimensions to match the 1920×1080 parent (as in a real
    // layout, where a parent element can never exceed the window).
    vi.stubGlobal("innerWidth", 1920);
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
    renderer.scalingMode = "padding";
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
    renderer.scalingMode = "padding";
    // 320×240 viewport in a 1920×1080 parent.
    //   maxH = min(1080, 1080 * 0.75) = 810
    //   scale = floor(min(1920/320, 810/240)) = floor(min(6, 3.375)) = 3
    //   canvas = 960×720
    renderer.setViewport(320, 240);
    expect(canvas.width).toBe(960);
    expect(canvas.height).toBe(720);
  });

  // ── Scaling modes ──────────────────────────────────────────────────

  it("two-pass scaling fills the viewport fractionally (no integer floor)", () => {
    const renderer = new Renderer(canvas);
    // 320×240 in a 1920×1080 parent. Fill modes use the WHOLE parent area
    // (no 0.75 cap — that's a padding-mode convention), so maxH = 1080.
    // padding scale = floor(min(6, min(1080,810)/240)) = floor(min(6, 3.375)) = 3 → 960×720.
    renderer.scalingMode = "two-pass";
    renderer.setViewport(320, 240);
    // Fractional aspect-fit: min(1920/320, 1080/240) = 4.5 → 1440×1080.
    expect(canvas.width).toBe(1440);
    expect(canvas.height).toBe(1080);
  });

  it("fill modes are capped by the parent when smaller than the viewport", () => {
    const renderer = new Renderer(canvas);
    // A compact parent should cap the fill even though the 0.75 viewport
    // cap is lifted: maxH = min(480, 1080) = 480.
    stubParent(canvas, 640, 480);
    renderer.scalingMode = "two-pass";
    renderer.setViewport(320, 240);
    // min(640/320, 480/240) = 2 → 640×480.
    expect(canvas.width).toBe(640);
    expect(canvas.height).toBe(480);
  });

  it("fill modes are capped by the window when the parent exceeds it", () => {
    // Defense in depth against a content-driven parent: a parent whose
    // client size is larger than the window must never grow the canvas
    // beyond the viewport (that was the feedback-loop bug).
    vi.stubGlobal("innerWidth", 800);
    vi.stubGlobal("innerHeight", 600);
    stubParent(canvas, 1920, 1080); // parent larger than the window
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "two-pass";
    renderer.setViewport(320, 240);
    // min(min(1920,800)/320, min(1080,600)/240) = min(2.5, 2.5) = 2.5 → 800×600.
    expect(canvas.width).toBe(800);
    expect(canvas.height).toBe(600);
  });

  it("scaling draw uploads the size uniforms and uses the scaling program", () => {
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "two-pass";
    renderer.setViewport(320, 240);
    mockGL.uniform2f.mockClear();
    renderer.uploadFrame(makePixels(320, 240), 320, 240);
    // Two uniform2f calls: u_videoSize + u_canvasSize.
    expect(mockGL.uniform2f).toHaveBeenCalledTimes(2);
    expect(mockGL.uniform2f).toHaveBeenCalledWith(expect.anything(), 320, 240);
    expect(mockGL.uniform2f).toHaveBeenCalledWith(expect.anything(), canvas.width, canvas.height);
  });

  // ── Pi 4 render path 3.4 (docs/PERF.md) — cached canvas fit ────────

  it("re-measures every draw when the platform has no ResizeObserver", () => {
    // The cache is only safe while something watches the parent. Without a
    // ResizeObserver a parent that resizes without a window resize event
    // would never invalidate, so the renderer must fall back to measuring
    // every frame — slower, but never stale. jsdom has no ResizeObserver,
    // which is exactly the path this asserts.
    expect(typeof ResizeObserver).toBe("undefined");
    const renderer = new Renderer(canvas);
    renderer.setViewport(320, 240);
    expect(canvas.width).toBe(1440);

    // Parent shrinks with no resize event and no explicit invalidation.
    stubParent(canvas, 640, 480);
    renderer.uploadFrame(makePixels(320, 240), 320, 240);
    expect(canvas.width).toBe(640);
  });

  it("invalidateFit is safe to call when nothing has changed", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(320, 240);
    const before = canvas.width;
    renderer.invalidateFit();
    renderer.uploadFrame(makePixels(320, 240), 320, 240);
    expect(canvas.width).toBe(before);
  });

  // ── Pi 4 render path 3.2 (docs/PERF.md) — context attributes ───────

  it("asks for an opaque drawing buffer with no depth or stencil", () => {
    // These are bandwidth, not cosmetics: an alpha channel makes the
    // compositor blend the canvas over the page every frame, and on a tiled
    // GPU an attached depth buffer is written and resolved per frame. A
    // fullscreen opaque quad needs none of it.
    let attrs: any;
    HTMLCanvasElement.prototype.getContext = function (
      type: string,
      options?: any,
    ): any {
      if (type === "webgl2") {
        attrs = options;
        return mockGL;
      }
      return null;
    };
    new Renderer(canvas);
    expect(attrs).toMatchObject({
      alpha: false,
      depth: false,
      stencil: false,
      antialias: false,
      preserveDrawingBuffer: false,
    });
  });

  // ── Pi 4 render path 3.1 (docs/PERF.md) — integer-scale fast path ──
  //
  // Sharp-bilinear does four texture taps to produce what one tap would
  // whenever the canvas is an exact integer multiple of the texture. The
  // cheap path must be taken there, and ONLY there.

  it("an exact integer scale draws with the one-tap program, not the scaling shader", () => {
    // 1280×960 parent, 320×240 video → scale exactly 4 on both axes.
    stubParent(canvas, 1280, 960);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "two-pass";
    renderer.setViewport(320, 240);
    expect(canvas.width).toBe(1280);
    expect(canvas.height).toBe(960);

    mockGL.uniform2f.mockClear();
    mockGL.drawArrays.mockClear();
    renderer.uploadFrame(makePixels(320, 240), 320, 240);

    // u_videoSize / u_canvasSize belong to the scaling program alone, so no
    // uniform2f means the one-tap program ran.
    expect(mockGL.uniform2f).not.toHaveBeenCalled();
    expect(mockGL.drawArrays).toHaveBeenCalledTimes(1);
  });

  it("a fractional scale keeps the sharp-bilinear program", () => {
    // 1920×1080 parent, 320×240 video → 4.5, not an integer.
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "two-pass";
    renderer.setViewport(320, 240);
    mockGL.uniform2f.mockClear();
    renderer.uploadFrame(makePixels(320, 240), 320, 240);
    expect(mockGL.uniform2f).toHaveBeenCalledTimes(2);
  });

  it("different whole factors per axis still take the one-tap path", () => {
    // The prescale is per axis, so a GOP whose aspect differs from the
    // viewport (1280/160 = 8 across, 960/240 = 4 down) is still an exact
    // nearest-neighbour case on each axis.
    stubParent(canvas, 1280, 960);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "two-pass";
    renderer.setViewport(320, 240);
    mockGL.uniform2f.mockClear();
    renderer.uploadFrame(makePixels(160, 240), 160, 240);
    expect(mockGL.uniform2f).not.toHaveBeenCalled();
  });

  it("a multi-res GOP with a fractional factor keeps the shader", () => {
    stubParent(canvas, 1280, 960);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "two-pass";
    renderer.setViewport(320, 240);
    mockGL.uniform2f.mockClear();
    renderer.uploadFrame(makePixels(150, 240), 150, 240); // 1280/150 ≈ 8.53
    expect(mockGL.uniform2f).toHaveBeenCalledTimes(2);
  });

  it("padding mode with a non-dividing GOP uses the shader, not a skewed nearest", () => {
    stubParent(canvas, 1280, 960);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "padding";
    renderer.setViewport(320, 240);
    mockGL.uniform2f.mockClear();
    renderer.uploadFrame(makePixels(300, 240), 300, 240);
    expect(mockGL.uniform2f).toHaveBeenCalledTimes(2);
  });

  it("smooth mode never takes the one-tap path and clears u_sharp", () => {
    stubParent(canvas, 1280, 960);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "smooth";
    renderer.setViewport(320, 240);
    mockGL.uniform1f.mockClear();
    renderer.uploadFrame(makePixels(320, 240), 320, 240);
    expect(mockGL.uniform1f).toHaveBeenCalledWith(expect.anything(), 0);
  });

  it("a CRT preset draws in ONE pass straight from the video texture", () => {
    // The CRT tier filters in source space itself: no scaling pre-pass and
    // no intermediate framebuffer, at integer and fractional scales alike.
    for (const [w, h] of [[1280, 960], [1920, 1080]]) {
      stubParent(canvas, w, h);
      const renderer = new Renderer(canvas);
      renderer.crtPreset = "shadow-mask";
      renderer.setViewport(320, 240);
      mockGL.drawArrays.mockClear();
      mockGL.uniform3f.mockClear();
      renderer.uploadFrame(makePixels(320, 240), 320, 240);
      expect(mockGL.drawArrays).toHaveBeenCalledTimes(1);
      expect(mockGL.uniform3f).toHaveBeenCalledTimes(2); // u_scan + u_geom
      expect(mockGL.createFramebuffer).not.toHaveBeenCalled();
      renderer.dispose();
    }
  });

  // ── CRT Deluxe ─────────────────────────────────────────────────────

  it("Deluxe compiles lazily — nothing extra until it is selected", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(320, 240);
    const programs = mockGL.createProgram.mock.calls.length;
    renderer.uploadFrame(makePixels(320, 240), 320, 240);
    expect(mockGL.createProgram.mock.calls.length).toBe(programs);
    expect(mockGL.createFramebuffer).not.toHaveBeenCalled();

    renderer.crtDeluxe = { preset: "crt-26", details: 0.6, destruction: 0.5, curvature: 0.1 };
    mockGL.drawArrays.mockClear();
    renderer.uploadFrame(makePixels(320, 240), 320, 240);
    expect(mockGL.createProgram.mock.calls.length).toBe(programs + 2); // post + blend
    expect(mockGL.createFramebuffer).toHaveBeenCalledTimes(3); // lite + 2 accum
    expect(mockGL.drawArrays).toHaveBeenCalledTimes(2); // CRT pass → FBO, post → canvas

    // Second frame reuses everything.
    renderer.uploadFrame(makePixels(320, 240), 320, 240);
    expect(mockGL.createProgram.mock.calls.length).toBe(programs + 2);
  });

  it("a ghosting preset adds the accumulator pass", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(320, 240);
    renderer.crtDeluxe = { preset: "crt-50", details: 0.3, destruction: 1, curvature: 1 };
    mockGL.drawArrays.mockClear();
    renderer.uploadFrame(makePixels(320, 240), 320, 240);
    expect(mockGL.drawArrays).toHaveBeenCalledTimes(3);
  });

  it("falls back to the CRT tier and reports it when Deluxe cannot run", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(320, 240);
    mockGL.checkFramebufferStatus.mockReturnValue(0);
    const onUnavailable = vi.fn();
    renderer.onDeluxeUnavailable = onUnavailable;
    renderer.crtDeluxe = { preset: "crt-26", details: 0.6, destruction: 0.5, curvature: 0.1 };
    mockGL.drawArrays.mockClear();
    renderer.uploadFrame(makePixels(320, 240), 320, 240);
    expect(onUnavailable).toHaveBeenCalledTimes(1);
    expect(renderer.crtDeluxe).toBeNull();
    expect(mockGL.drawArrays).toHaveBeenCalledTimes(1);
  });

  it("dispose releases the Deluxe programs and targets", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(320, 240);
    renderer.crtDeluxe = { preset: "crt-26", details: 0.6, destruction: 0.5, curvature: 0.1 };
    renderer.uploadFrame(makePixels(320, 240), 320, 240);
    renderer.dispose();
    expect(mockGL.deleteProgram).toHaveBeenCalledTimes(5);
    expect(mockGL.deleteFramebuffer).toHaveBeenCalledTimes(3);
    expect(mockGL.deleteTexture).toHaveBeenCalledTimes(4); // video + 3 targets
  });

  // ── Pixel aspect (PAR_4_3) ─────────────────────────────────────────

  it("PAR 4:3 fits 320×200 into a 4:3 box in fill modes", () => {
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "two-pass";
    renderer.setPixelAspect(1.2);
    renderer.setViewport(320, 200);
    expect(canvas.width).toBe(1440);
    expect(canvas.height).toBe(1080);
  });

  it("square pixels keep the stored 16:10 aspect", () => {
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "two-pass";
    renderer.setViewport(320, 200);
    expect(canvas.width).toBe(1728);
    expect(canvas.height).toBe(1080);
  });

  it("integer mode with PAR keeps a whole width and a height of round(H·1.2·n)", () => {
    // 1920×1080 parent → 0.75 cap = 810 px tall; 240·n ≤ 810 → n = 3.
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "padding";
    renderer.setPixelAspect(1.2);
    renderer.setViewport(320, 200);
    expect(canvas.width).toBe(960);
    expect(canvas.height).toBe(720);
    // 720 / 200 = 3.6: rows are sharp-bilinear, not the one-tap path.
    mockGL.uniform2f.mockClear();
    renderer.uploadFrame(makePixels(320, 200), 320, 200);
    expect(mockGL.uniform2f).toHaveBeenCalledTimes(2);
  });

  it("integer mode with PAR at 5× is exact on both axes and takes one tap", () => {
    stubParent(canvas, 1600, 1600);
    vi.stubGlobal("innerHeight", 1600);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "padding";
    renderer.setPixelAspect(1.2);
    renderer.setViewport(320, 200);
    expect(canvas.width).toBe(1600);
    expect(canvas.height).toBe(1200);
    mockGL.uniform2f.mockClear();
    renderer.uploadFrame(makePixels(320, 200), 320, 200);
    expect(mockGL.uniform2f).not.toHaveBeenCalled();
  });

  it("PAR also holds at DPR 2", () => {
    vi.stubGlobal("devicePixelRatio", 2);
    stubParent(canvas, 800, 600);
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "two-pass";
    renderer.setPixelAspect(1.2);
    renderer.setViewport(320, 200);
    expect(canvas.width / canvas.height).toBeCloseTo(4 / 3, 2);
    expect(parseFloat(canvas.style.width) * 2).toBe(canvas.width);
  });

  it("changing the pixel aspect re-fits the canvas", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(320, 200);
    expect(canvas.height).toBe(1080);
    const w = canvas.width;
    renderer.setPixelAspect(1.2);
    expect(canvas.width).toBeLessThan(w);
    renderer.setPixelAspect(1);
    expect(canvas.width).toBe(w);
  });

  // ── Pi 4 render path 3.3 (docs/PERF.md) — texture respecify vs overwrite

  it("a repeat upload at the same size overwrites the texture instead of reallocating", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(320, 240);

    renderer.uploadFrame(makePixels(320, 240), 320, 240);
    // First upload allocates.
    expect(mockGL.texImage2D).toHaveBeenCalledTimes(1);
    expect(mockGL.texSubImage2D).not.toHaveBeenCalled();

    mockGL.texImage2D.mockClear();
    renderer.uploadFrame(makePixels(320, 240), 320, 240);
    expect(mockGL.texImage2D).not.toHaveBeenCalled();
    expect(mockGL.texSubImage2D).toHaveBeenCalledTimes(1);
    expect(mockGL.texSubImage2D).toHaveBeenLastCalledWith(
      expect.any(Number), // TEXTURE_2D
      0,                  // level
      0,                  // xoffset
      0,                  // yoffset
      320,
      240,
      expect.any(Number), // RGBA
      expect.any(Number), // UNSIGNED_BYTE
      expect.any(Uint8Array),
    );
  });

  it("a dimension change reallocates — the multi-res path must not sub-image", () => {
    const renderer = new Renderer(canvas);
    renderer.setViewport(320, 240);
    renderer.uploadFrame(makePixels(320, 240), 320, 240);
    mockGL.texImage2D.mockClear();
    mockGL.texSubImage2D.mockClear();

    // A smaller GOP: writing it into the old 320×240 storage would leave the
    // previous frame's pixels around the edges.
    renderer.uploadFrame(makePixels(160, 120), 160, 120);
    expect(mockGL.texSubImage2D).not.toHaveBeenCalled();
    expect(mockGL.texImage2D).toHaveBeenCalledTimes(1);
  });

  // ── uploadFrame with setViewport ───────────────────────────────────

  it("uploadFrame keeps viewport at setViewport dimensions across multiple calls with different frame sizes", () => {
    const renderer = new Renderer(canvas);
    renderer.scalingMode = "padding";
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
    renderer.scalingMode = "padding";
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

  it("caches u_texture uniform locations once at construction (not per draw)", () => {
    const renderer = new Renderer(canvas);
    // Constructor: main (u_texture) + scaling (4 uniforms) + CRT (6) = 11.
    expect(mockGL.getUniformLocation).toHaveBeenCalledTimes(11);
    renderer.setViewport(320, 200);
    // A subsequent draw must not re-fetch uniform locations.
    renderer.uploadFrame(makePixels(320, 200), 320, 200);
    expect(mockGL.getUniformLocation).toHaveBeenCalledTimes(11);
  });

  // ── dispose ────────────────────────────────────────────────────────

  it("dispose() deletes all GL resources and loses the context", () => {
    const renderer = new Renderer(canvas);
    renderer.dispose();

    // main + scaling + CRT.
    expect(mockGL.deleteProgram).toHaveBeenCalledTimes(3);
    expect(mockGL.deleteBuffer).toHaveBeenCalledTimes(2); // pos + tex
    expect(mockGL.deleteVertexArray).toHaveBeenCalledTimes(1);
    expect(mockGL.deleteTexture).toHaveBeenCalledTimes(1);
    expect(mockGL.getExtension).toHaveBeenCalledWith("WEBGL_lose_context");
  });

  it("dispose() is idempotent (safe to call twice)", () => {
    const renderer = new Renderer(canvas);
    expect(() => {
      renderer.dispose();
      renderer.dispose();
    }).not.toThrow();
  });

  it("compileProgram releases shaders after linking", () => {
    const renderer = new Renderer(canvas);
    expect(renderer).toBeInstanceOf(Renderer);
    // 2 per program × 3 programs (main + scaling + CRT).
    expect(mockGL.deleteShader).toHaveBeenCalledTimes(6);
  });
});
