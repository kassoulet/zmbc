/**
 * WebGL renderer: viewport scaling (integer / sharp bilinear / smooth) with
 * pixel-aspect correction, the source-space CRT tier, and the lazily
 * compiled CRT Deluxe post-processing tier.
 */
import {
  CRTPreset,
  CRT_LITE_FRAGMENT,
  CRT_VERTEX,
  CrtLiteParams,
  crtParams,
  NEAREST_FRAGMENT,
  NEAREST_VERTEX,
  NOFLIP_VERTEX,
  SCALING_TWOPASS_FRAGMENT,
  ScalingMode,
} from "./shaders";
import {
  CRT_DELUXE_BLEND_FRAGMENT,
  CRT_DELUXE_POST_FRAGMENT,
  CrtDeluxeSettings,
  deluxeLiteParams,
  deluxePostUniforms,
  ghostMix,
} from "./crt-deluxe";

/** Main-thread cost of the most recent [`Renderer.uploadFrame`], in ms.
 *
 *  Both figures are wall time on the main thread, **not** GPU time: WebGL
 *  calls queue commands rather than executing them, so what these measure is
 *  the driver work that blocks the thread — `texImage2D`'s reallocate-and-
 *  copy of the whole frame, and the draw's state setup. On a desktop GPU
 *  that is a fraction of a millisecond and invisible; on a Raspberry Pi 4 the
 *  upload alone can take a double-digit slice of the frame budget, which is
 *  exactly the case this instrumentation exists to expose.
 *
 *  A true GPU-side figure would need `EXT_disjoint_timer_query_webgl2`, which
 *  the browsers this player targets do not expose. The play loop measures the
 *  complementary half — when the picture actually reached the screen — since
 *  only it can observe the next compositor tick. */
export interface RenderTiming {
  /** `texImage2D` (texture upload) cost of the last frame. */
  uploadMs: number;
  /** `draw()` cost of the last frame: canvas reconcile + shader passes. */
  drawMs: number;
}

/** An offscreen colour target (CRT Deluxe passes). */
interface RenderTarget {
  fbo: WebGLFramebuffer;
  tex: WebGLTexture;
  w: number;
  h: number;
}

/** Lazily created CRT Deluxe GL state. */
interface DeluxeState {
  post: WebGLProgram;
  blend: WebGLProgram;
  postLoc: Record<string, WebGLUniformLocation | null>;
  blendLoc: Record<string, WebGLUniformLocation | null>;
  /** CRT-tier output. */
  lite: RenderTarget;
  /** Ghost accumulator ping-pong. */
  accum: [RenderTarget, RenderTarget];
  accumRead: number;
  /** Accumulator contents are stale (resized / ghosting just enabled). */
  accumFresh: boolean;
}

export class Renderer {
  private gl: WebGL2RenderingContext;
  /** One-tap NEAREST program: integer scales and the Pi fast path. */
  private mainProgram: WebGLProgram;
  /** Sharp-bilinear / bilinear scaling program. */
  private scaleProgram: WebGLProgram;
  /** Source-space CRT-tier program (all presets are uniform sets over it). */
  private crtProgram: WebGLProgram;
  /** Cached uniform locations, fetched once per program — fetching them on
   *  every `draw()` (i.e. every rendered frame) is wasted work. */
  private mainTexLoc: WebGLUniformLocation;
  private scaleLoc: Record<"tex" | "videoSize" | "canvasSize" | "sharp", WebGLUniformLocation | null>;
  private crtLoc: Record<"tex" | "videoSize" | "canvasSize" | "scan" | "mask" | "geom", WebGLUniformLocation | null>;
  /** CRT Deluxe programs + targets, created on first use. */
  private _deluxe: DeluxeState | null = null;
  /** Set when Deluxe could not be initialised; it is not retried. */
  private _deluxeFailed = false;
  private _t0 = typeof performance === "undefined" ? 0 : performance.now();
  private texture: WebGLTexture;
  private vao: WebGLVertexArrayObject;
  /** Fullscreen-quad position buffer. Retained so `dispose()` can release it. */
  private _posBuf: WebGLBuffer;
  /** Fullscreen-quad texcoord buffer. Retained so `dispose()` can release it. */
  private _texBuf: WebGLBuffer;
  private canvas: HTMLCanvasElement;
  private videoW = 0;
  private videoH = 0;
  /** Width (px) of the most recent texture upload. Tracks dims that
   *  `texImage2D` was called with so future uploads of the same
   *  dimensions skip the GPU reallocation (see `uploadFrame`). */
  private _texW = 0;
  /** Height (px) of the most recent texture upload. Symmetric with
   *  [`Renderer._texW`]. */
  private _texH = 0;

  /** Memoized result of [`Renderer._fitSize`], in device pixels.
   *
   *  Computing it reads `getComputedStyle(parent)` and `parent.clientWidth`,
   *  both of which flush pending style and layout. That ran once per rendered
   *  frame (docs/PERF.md, Pi 4 render path, 3.4) to recompute a value that only moves when the parent
   *  box or the DPR does — so it is cached, and invalidated from the events
   *  that actually change it. `null` means "recompute on next use". */
  private _fitCache: { w: number; h: number } | null = null;
  /** Watches the canvas's parent so a layout change that does NOT raise a
   *  window resize (fullscreen, a sibling panel opening, a flex reflow) still
   *  invalidates the cached fit. Null when the platform has no
   *  `ResizeObserver` — see `_fitCacheUsable`. */
  private _resizeObserver: ResizeObserver | null = null;
  /** The element `_resizeObserver` is currently watching, so a reparented
   *  canvas re-targets instead of observing a detached node. */
  private _observedParent: Element | null = null;
  /** DPR the cached fit was computed at. A zoom or monitor change moves the
   *  device-pixel size without touching the CSS box, which no
   *  `ResizeObserver` reports. */
  private _fitCacheDpr = 0;

  /** Cost of the last [`Renderer.uploadFrame`]. Mutated in place every frame
   *  so a reader can hold the object rather than re-fetching it. */
  public readonly timing: RenderTiming = { uploadMs: 0, drawMs: 0 };

  /** CRT-tier preset. Ignored while [`Renderer.crtDeluxe`] is set. */
  public crtPreset: CRTPreset = "off";
  /** CRT Deluxe settings; `null` = Deluxe off. When the GPU cannot run the
   *  Deluxe pipeline the renderer clears this, draws the preset's CRT-tier
   *  image instead and calls [`Renderer.onDeluxeUnavailable`]. */
  public crtDeluxe: CrtDeluxeSettings | null = null;
  /** Called once if CRT Deluxe had to be disabled. */
  public onDeluxeUnavailable: (() => void) | null = null;
  /** Viewport scaling mode: `padding` keeps the classic integer-scaled,
   *  letterboxed canvas; `two-pass` / `smooth` fill the whole viewport with a
   *  fractional scale. Defaults to `two-pass` (Sharp Bilinear); the player
   *  overrides it from the saved preference. Changing it re-fits the canvas
   *  on the next draw. */
  public scalingMode: ScalingMode = "two-pass";
  /** Displayed height of one source pixel relative to its width: 1 for
   *  square pixels, 1.2 for the header's `PAR_4_3` (320×200 → 4:3). Set via
   *  [`Renderer.setPixelAspect`]. */
  private pixelAspect = 1;

  /** Multi-mode files (GOPs of different sizes): when true the canvas follows
   *  each frame's own size and keeps that mode's aspect, so a 320×200 GOP and
   *  a 640×480 GOP are each shown undistorted. Off, the viewport stays pinned
   *  to [`Renderer.setViewport`] and a smaller frame is stretched to fill it. */
  followFrameSize = false;

  /** Pixel aspect for a frame of this size, used when `followFrameSize` is on
   *  and the size changes (a mode's pixels may or may not be square). */
  framePixelAspect: ((width: number, height: number) => number) | null = null;

  /** Called when `followFrameSize` switches to a frame of another size, so the
   *  view can show the current mode's resolution. */
  onFrameSizeChange: ((width: number, height: number) => void) | null = null;

  constructor(canvas: HTMLCanvasElement) {
    // Context attributes are a bandwidth decision, not a cosmetic one, on a
    // tiled memory-bound GPU (docs/PERF.md, Pi 4 render path, 3.2):
    //  - `alpha: false` — the player draws an opaque picture, so the
    //    compositor can blit it instead of blending it over the page every
    //    frame. Left at its `true` default this is the costliest of the three.
    //  - `depth` / `stencil` — a fullscreen quad tests neither, and on a tiler
    //    an attached depth buffer is written and resolved per frame. Stencil
    //    already defaults to false; stated so a later edit cannot flip it.
    const gl = canvas.getContext("webgl2", {
      alpha: false,
      depth: false,
      stencil: false,
      antialias: false,
      preserveDrawingBuffer: false,
    });
    if (!gl) throw new Error("WebGL2 not available");
    this.gl = gl;
    this.canvas = canvas;

    this.mainProgram = compileProgram(gl, NEAREST_VERTEX, NEAREST_FRAGMENT);
    this.scaleProgram = compileProgram(gl, NEAREST_VERTEX, SCALING_TWOPASS_FRAGMENT);
    this.crtProgram = compileProgram(gl, CRT_VERTEX, CRT_LITE_FRAGMENT);

    this.mainTexLoc = gl.getUniformLocation(this.mainProgram, "u_texture")!;
    const sp = this.scaleProgram;
    this.scaleLoc = {
      tex: gl.getUniformLocation(sp, "u_texture"),
      videoSize: gl.getUniformLocation(sp, "u_videoSize"),
      canvasSize: gl.getUniformLocation(sp, "u_canvasSize"),
      sharp: gl.getUniformLocation(sp, "u_sharp"),
    };
    const cp = this.crtProgram;
    this.crtLoc = {
      tex: gl.getUniformLocation(cp, "u_texture"),
      videoSize: gl.getUniformLocation(cp, "u_videoSize"),
      canvasSize: gl.getUniformLocation(cp, "u_canvasSize"),
      scan: gl.getUniformLocation(cp, "u_scan"),
      mask: gl.getUniformLocation(cp, "u_mask"),
      geom: gl.getUniformLocation(cp, "u_geom"),
    };

    // VAO for fullscreen quad
    this.vao = gl.createVertexArray()!;
    gl.bindVertexArray(this.vao);

    const posBuf = gl.createBuffer()!;
    gl.bindBuffer(gl.ARRAY_BUFFER, posBuf);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([
      -1, -1,  1, -1,  1,  1,
      -1, -1,  1,  1, -1,  1,
    ]), gl.STATIC_DRAW);
    this._posBuf = posBuf;

    // Position attribute for both programs — a_pos at location 0 for all shaders.

    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);

    // Texcoord buffer — used by mainProgram and the direct scaling draw
    // (both NEAREST_VERTEX variants forward a_tex into the v_uv varying).
    const texBuf = gl.createBuffer()!;
    gl.bindBuffer(gl.ARRAY_BUFFER, texBuf);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([
      0, 1,  1, 1,  1, 0,
      0, 1,  1, 0,  0, 0,
    ]), gl.STATIC_DRAW);
    this._texBuf = texBuf;

    // Enable texcoord attribute — it's only used by mainProgram but having it
    // enabled doesn't hurt the CRT program (it just ignores it).
    gl.enableVertexAttribArray(1);
    gl.vertexAttribPointer(1, 2, gl.FLOAT, false, 0, 0);

    gl.bindVertexArray(null);

    // Create the video texture
    this.texture = gl.createTexture()!;
    gl.bindTexture(gl.TEXTURE_2D, this.texture);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  }

  /** GPU identity and limits, for the console profile and bug reports.
   *
   *  `WEBGL_debug_renderer_info` is masked by default in Firefox and Safari
   *  as a fingerprinting surface, so both strings are frequently null — that
   *  is the normal case, not an error, and the caller reports it as masked
   *  rather than treating it as a failure. */
  debugInfo(): { renderer: string | null; vendor: string | null; maxTextureSize: number | null } {
    const gl = this.gl;
    let renderer: string | null = null;
    let vendor: string | null = null;
    try {
      const ext = gl.getExtension("WEBGL_debug_renderer_info");
      if (ext) {
        renderer = gl.getParameter(ext.UNMASKED_RENDERER_WEBGL) ?? null;
        vendor = gl.getParameter(ext.UNMASKED_VENDOR_WEBGL) ?? null;
      }
    } catch {
      /* extension absent or blocked — masked, as above */
    }
    let maxTextureSize: number | null = null;
    try {
      maxTextureSize = gl.getParameter(gl.MAX_TEXTURE_SIZE) ?? null;
    } catch {
      /* mock contexts in tests do not implement every parameter */
    }
    return { renderer, vendor, maxTextureSize };
  }

  /** Canvas backing-store size in device pixels, for the console profile. */
  get backingStore(): { w: number; h: number } {
    return { w: this.canvas.width, h: this.canvas.height };
  }

  /** Set a fixed viewport size (from the header's max dimensions for
   *  multi-res files). Once set, the canvas stays at these dimensions
   *  regardless of individual frame sizes — smaller GOP frames are
   *  nearest-neighbour scaled to fill the viewport by the WebGL shader. */
  setViewport(w: number, h: number): void {
    this.videoW = w;
    this.videoH = h;
    this.resize();
  }

  /** Set the displayed height of a source pixel relative to its width
   *  (1 = square; 1.2 = `PAR_4_3`, where 320×200 is shown as 4:3). The
   *  texture keeps its stored size — only the canvas fit changes. */
  setPixelAspect(par: number): void {
    const v = Number.isFinite(par) && par > 0 ? par : 1;
    if (v === this.pixelAspect) return;
    this.pixelAspect = v;
    this.resize();
  }

  /** Current pixel aspect (see [`Renderer.setPixelAspect`]). */
  get pixelAspectRatio(): number {
    return this.pixelAspect;
  }

  /** Upload RGBA pixel data and draw. WebGL's `texImage2D` reallocates
   *  the GPU-side storage automatically when the dimensions differ from
   *  the prior upload — that's the multi-res path: a 32×32 GOP
   *  followed by a 16×16 GOP reuses the same texture handle, the driver
   *  resizes the underlying memory.
   *
   *  The viewport (`videoW`/`videoH`) stays pinned to the header's max
   *  dimensions (set via [`Renderer.setViewport`]) so the canvas never
   *  resizes when a different-resolution GOP plays — the WebGL nearest-
   *  neighbour sampler stretches the (potentially smaller) texture to
   *  fill the fixed viewport.
   *
   *  Defensively validates the pixel buffer size before uploading to avoid
   *  `INVALID_OPERATION: texImage2D: ArrayBufferView not big enough for
   *  request` errors when the per-GOP dimensions reported by the decoder
   *  transiently disagree with the actual frame buffer size (e.g. during
   *  multi-res GOP boundary transitions or background-decode races).
   *  When the buffer is undersized, clamps the height to what the buffer
   *  can actually fill and logs a warning for debugging. */
  uploadFrame(pixels: Uint8Array, width: number, height: number): void {
    const gl = this.gl;
    const expected = width * height * 4;

    // Defensive clamp: if the pixel buffer is smaller than expected,
    // reduce the upload height to match the available data. This prevents
    // WebGL `INVALID_OPERATION` errors from transient multi-res dimension
    // mismatches while still rendering the partial frame correctly.
    //
    // We keep `videoW`/`videoH` at the ORIGINAL dimensions so the canvas
    // doesn't visually resize (which would cause an ugly pop). The clamped
    // texture is sampled at normal UV coordinates, showing only the top
    // portion of the frame — less jarring than a canvas resize.
    let uploadW = width;
    let uploadH = height;
    if (pixels.length < expected) {
      const actualH = Math.floor(pixels.length / (width * 4));
      if (actualH > 0) {
        uploadH = actualH;
        console.warn(
          `Renderer: pixel buffer ${pixels.length}B undersized for ${width}×${height}` +
          ` (need ${expected}B) — clamped to ${width}×${uploadH}`
        );
      } else {
        // Can't fill even one full row — skip this frame entirely.
        console.warn(`Renderer: pixel buffer too small (${pixels.length}B for ${width}×${height}) — skipping frame`);
        return;
      }
    }

    // NOTE: videoW/videoH are NOT updated here — they are pinned to the
    // header's max dimensions by [`Renderer.setViewport`] so the viewport
    // stays fixed even when individual GOP frames have different sizes.
    // Only the texture allocation dimensions are updated.
    //
    // Defensive fallback: if setViewport() hasn't been called yet (e.g.
    // tests that create a Renderer and call uploadFrame directly), use
    // the frame's own dimensions as the viewport size.
    if (this.videoW === 0) {
      this.videoW = width;
      this.videoH = height;
    }
    // Multi-mode: the picture is shown at its own size and aspect. `draw()`
    // reconciles the canvas before drawing, so only the memo needs dropping.
    if (this.followFrameSize && (this.videoW !== width || this.videoH !== height)) {
      this.videoW = width;
      this.videoH = height;
      const par = this.framePixelAspect?.(width, height);
      if (par !== undefined && Number.isFinite(par) && par > 0) this.pixelAspect = par;
      this.invalidateFit();
      this.onFrameSizeChange?.(width, height);
    }
    // Same dimensions as the last upload → overwrite the existing storage
    // instead of respecifying it. `texImage2D` reallocates the texture's
    // GPU-side storage every call; `texSubImage2D` writes into what is
    // already there. For a single-resolution file — the overwhelming
    // majority — that is every frame after the first. This is the
    // optimization `_texW`/`_texH` were introduced for and, until the Pi 4 render
    // path work (docs/PERF.md, 3.3), never actually performed.
    const sameSize = uploadW === this._texW && uploadH === this._texH;
    this._texW = uploadW;
    this._texH = uploadH;

    const tUpload = performance.now();
    gl.bindTexture(gl.TEXTURE_2D, this.texture);
    if (sameSize) {
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, uploadW, uploadH, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
    } else {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, uploadW, uploadH, 0, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
    }
    this.timing.uploadMs = performance.now() - tUpload;

    const tDraw = performance.now();
    this.draw();
    this.timing.drawMs = performance.now() - tDraw;
  }

  /** Resize canvas to fit parent while preserving integer scale. */
  resize(): void {
    this.invalidateFit();
    this._reconcileCanvasSize();
    this.draw();
  }

  /** Discard the memoized canvas fit so the next draw re-measures the parent.
   *
   *  Public because the owning view knows about layout changes the renderer
   *  cannot see. Calling it spuriously costs one extra measurement; not
   *  calling it when the layout moved leaves the canvas at a stale size, so
   *  when in doubt, call it. */
  invalidateFit(): void {
    this._fitCache = null;
  }

  /** [`Renderer._fitSize`] behind the memo.
   *
   *  The cache is only trusted when a `ResizeObserver` is watching the parent:
   *  without one, a parent that resizes without a window resize event would
   *  never invalidate, and the canvas would silently stop tracking its box.
   *  On such a platform this degrades to the original measure-every-frame
   *  behaviour, which is slow but never wrong. */
  private _cachedFitSize(): { w: number; h: number } {
    const dpr = this._dpr();
    this._observeParent();
    if (this._fitCache && this._resizeObserver && this._fitCacheDpr === dpr) {
      return this._fitCache;
    }
    const fit = this._fitSize();
    this._fitCache = fit;
    this._fitCacheDpr = dpr;
    return fit;
  }

  /** Point the `ResizeObserver` at the canvas's current parent, creating it on
   *  first use. Re-targets if the canvas has been reparented; does nothing on
   *  a platform without `ResizeObserver` (older jsdom in the test suite). */
  private _observeParent(): void {
    const parent = this.canvas.parentElement;
    if (!parent || parent === this._observedParent) return;
    if (!this._resizeObserver) {
      if (typeof ResizeObserver === "undefined") return;
      this._resizeObserver = new ResizeObserver(() => this.invalidateFit());
    }
    if (this._observedParent) this._resizeObserver.unobserve(this._observedParent);
    this._resizeObserver.observe(parent);
    this._observedParent = parent;
  }

  /** Compute the canvas size that fits the parent element.
   *  Shared by [`Renderer.resize`] and [`Renderer.draw`] so the scale math
   *  lives in exactly one place. Returns the target (w, h).
   *
   *  - `padding` mode: integer scale (floor), letterboxed — the classic
   *    crisp look, unchanged.
   *  - `two-pass` mode: fractional aspect-fit — the canvas fills the whole
   *    viewport; the shader handles the smoothing. */
  /** Space actually available to the canvas inside `parent`.
   *
   *  `clientWidth`/`clientHeight` are the content box **plus padding**, so
   *  using them directly overstates the room by the padding on each axis.
   *  `.viewport` has no padding, but the subtraction stays as a guard: if a
   *  future layout ever adds padding, the canvas must fit the content box —
   *  as a flex item with the default `flex-shrink: 1` the browser would
   *  otherwise shrink it, leaving a fractional CSS box over an integer
   *  backing store and resampling the whole picture to bridge the two. With
   *  `image-rendering: pixelated` that resample is nearest at a non-integer
   *  ratio — uneven pixel columns and moiré on dithered content, in every
   *  scaling mode. */
  private _availableSpace(parent: Element | null): { w: number; h: number } {
    if (!parent) return { w: 0, h: 0 };
    let padX = 0;
    let padY = 0;
    try {
      // Guarded: test fixtures stub `parentElement` as a plain object, and
      // getComputedStyle rejects anything that is not an Element. Treating
      // such a parent as unpadded preserves the old arithmetic exactly.
      const cs = getComputedStyle(parent);
      const px = (v: string): number => {
        const n = parseFloat(v);
        return Number.isFinite(n) ? n : 0;
      };
      padX = px(cs.paddingLeft) + px(cs.paddingRight);
      padY = px(cs.paddingTop) + px(cs.paddingBottom);
    } catch {
      /* non-Element parent — no padding information available */
    }
    return {
      w: Math.max(0, parent.clientWidth - padX),
      h: Math.max(0, parent.clientHeight - padY),
    };
  }

  /** Physical device pixels per CSS pixel.
   *
   *  Everything else in this class works in CSS pixels, which is one step
   *  short of the glass: at 125% browser zoom or display scaling the
   *  compositor blows the canvas up by 1.25 on its way to the screen, and
   *  `image-rendering: pixelated` makes that a NEAREST resample. A perfect
   *  integer 2× canvas then reaches the eye as 2.5× — source rows rendered
   *  3, 2, 3, 2 device rows tall. So the scale math below
   *  runs in device pixels and `_reconcileCanvasSize` divides back out. */
  private _dpr(): number {
    const d = typeof window === "undefined" ? 1 : window.devicePixelRatio;
    return Number.isFinite(d) && d > 0 ? d : 1;
  }

  /** Returns the target backing-store size in **device** pixels. */
  private _fitSize(): { w: number; h: number } {
    const parent = this.canvas.parentElement;
    const dpr = this._dpr();
    const avail = this._availableSpace(parent);
    const maxW = avail.w * dpr;
    // The DISPLAYED picture: a non-square pixel aspect stretches rows only,
    // so the width stays the storage width (PAR_4_3: 320×200 → 320×240).
    const dispW = this.videoW;
    const dispH = this.videoH * this.pixelAspect;
    if (this.scalingMode === "padding") {
      // Padding mode letterboxes an integer-scaled canvas; the 0.75 viewport
      // cap keeps the player controls below visible on full-window layouts.
      // The floor() runs on device pixels, so the scale it picks is the
      // magnification actually reaching the screen. At fractional DPR that
      // costs size — 384×272 in a 960×680 device box takes 2×, not 2.5× —
      // which is the trade "crisp" exists to make.
      //
      // With a non-square pixel aspect the WIDTH is the exact multiple and
      // the height follows the aspect (320×200 at 4× → 1280×960); rows are
      // then sharp-bilinear, exact again whenever 1.2·n is whole (n = 5, 10).
      const maxH =
        (parent ? Math.min(avail.h, window.innerHeight * 0.75) : 0) * dpr;
      let scale = Math.floor(Math.min(maxW / dispW, maxH / dispH));
      if (scale < 1) scale = 1;
      return { w: dispW * scale, h: Math.max(1, Math.round(dispH * scale)) };
    }
    // Fill modes use the whole viewport area — no 0.75 cap. As defense in
    // depth, never size beyond the window itself: a content-driven parent
    // (flex column with no definite height) would otherwise feed the canvas
    // size back into `clientHeight` and grow unboundedly on every draw.
    const maxH =
      (parent
        ? Math.min(avail.h, window.innerHeight)
        : window.innerHeight) * dpr;
    const maxWCapped = Math.min(maxW, window.innerWidth * dpr);
    const scale = Math.min(maxWCapped / dispW, maxH / dispH);
    if (!Number.isFinite(scale) || scale <= 0) {
      return { w: dispW, h: Math.max(1, Math.round(dispH)) };
    }
    return {
      w: Math.max(1, Math.round(dispW * scale)),
      h: Math.max(1, Math.round(dispH * scale)),
    };
  }

  /** Reconcile the canvas backing store with the parent's current size,
   *  resizing (and clearing) it when the integer scale changed.
   *
   *  IMPORTANT: this must run BEFORE any GL draw calls. Assigning
   *  `canvas.width`/`canvas.height` clears the drawing buffer, so doing it
   *  after `drawArrays` wipes the frame that was just rendered — the canvas
   *  stays blank until the next draw (invisible during playback, persistent
   *  while paused). */
  private _reconcileCanvasSize(): void {
    if (this.videoW === 0 || this.videoH === 0) return;
    // `_fitSize` is in device pixels — the backing store's own unit. The CSS
    // box is the same picture measured in CSS pixels, so it divides by DPR
    // and may legitimately be fractional (768 device px at DPR 1.25 is
    // 614.4 CSS px, which lands back on 768 device px exactly).
    const { w, h } = this._cachedFitSize();
    const dpr = this._dpr();
    if (this.canvas.width !== w || this.canvas.height !== h) {
      this.canvas.width = w;
      this.canvas.height = h;
    }
    // Assigned outside the guard above: a DPR change can leave the device
    // size untouched while the CSS box must move (zoom 125%→100% at a window
    // size where both round to the same backing store). Guarded individually
    // so an unchanged value never dirties style.
    const cssW = `${w / dpr}px`;
    const cssH = `${h / dpr}px`;
    if (this.canvas.style.width !== cssW) this.canvas.style.width = cssW;
    if (this.canvas.style.height !== cssH) this.canvas.style.height = cssH;
  }

  private draw(): void {
    // Reconcile the canvas size first — resizing clears the drawing buffer,
    // so it must never happen after the frame is rendered (see
    // `_reconcileCanvasSize`).
    this._reconcileCanvasSize();
    const gl = this.gl;
    const cw = this.canvas.width;
    const ch = this.canvas.height;

    if (this.crtDeluxe) {
      const settings = this.crtDeluxe;
      if (this._drawDeluxe(cw, ch, settings)) {
        gl.bindVertexArray(null);
        return;
      }
      // Deluxe unavailable on this GPU: keep the preset's CRT-tier look.
      this.crtDeluxe = null;
      this._drawCrt(null, cw, ch, deluxeLiteParams(settings));
      gl.bindVertexArray(null);
      const cb = this.onDeluxeUnavailable;
      if (cb) cb();
      return;
    }

    const crt = crtParams(this.crtPreset);
    if (crt) {
      this._drawCrt(null, cw, ch, crt);
    } else if (this.scalingMode !== "smooth" && this._isIntegerScale(cw, ch)) {
      // Exact integer multiple on both axes: sharp bilinear provably
      // degenerates to NEAREST (see `_isIntegerScale`) — one tap.
      this._bindPass(null, cw, ch, this.texture);
      gl.useProgram(this.mainProgram);
      gl.uniform1i(this.mainTexLoc, 0);
      gl.drawArrays(gl.TRIANGLES, 0, 6);
    } else {
      this._drawScale(cw, ch);
    }
    gl.bindVertexArray(null);
  }

  /** Common per-pass state: target framebuffer + viewport, the quad, and
   *  `tex` on unit 0. */
  private _bindPass(fbo: WebGLFramebuffer | null, w: number, h: number, tex: WebGLTexture): void {
    const gl = this.gl;
    gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
    gl.viewport(0, 0, w, h);
    gl.bindVertexArray(this.vao);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, tex);
  }

  /** Texture dimensions of the frame on screen (per-GOP for multi-res). */
  private _texSize(): [number, number] {
    return [this._texW || this.videoW, this._texH || this.videoH];
  }

  /** True when the canvas is an exact integer multiple of the texture on
   *  each axis (the factors may differ — a 4:3 pixel aspect at 5×/6×, or a
   *  multi-res GOP of another aspect) — the case where the sharp-bilinear
   *  shader does four texture taps to produce what one tap would.
   *
   *  Why the outputs are identical, not merely similar: with `cw = texW * sx`
   *  and `ch = texH * sy` for integers `sx`, `sy`, the shader's per-axis
   *  `s = floor(canvas / video)` recovers them, so `intermediate` equals the
   *  canvas size. The centre of output pixel *(i, j)* then maps to
   *  `ipos = v_uv * intermediate - 0.5 = (i, j)` exactly, making `f` zero and
   *  `b0 == b1`; all four taps read the same texel and both `mix`es return it
   *  unchanged. That texel is `floor((i, j) / s)` — the nearest-neighbour
   *  source pixel. So this is a pure fragment-cost saving with no visual
   *  difference (docs/PERF.md, Pi 4 render path, 3.1). Excludes factors below 1 — a downscale is a
   *  different sampling problem and keeps the full shader. */
  private _isIntegerScale(cw: number, ch: number): boolean {
    const [texW, texH] = this._texSize();
    if (texW <= 0 || texH <= 0) return false;
    const sx = cw / texW;
    const sy = ch / texH;
    return sx >= 1 && sy >= 1 && Number.isInteger(sx) && Number.isInteger(sy);
  }

  /** Draw the video texture to the canvas with the scaling shader. */
  private _drawScale(cw: number, ch: number): void {
    const gl = this.gl;
    const [texW, texH] = this._texSize();
    this._bindPass(null, cw, ch, this.texture);
    gl.useProgram(this.scaleProgram);
    gl.uniform1i(this.scaleLoc.tex, 0);
    gl.uniform2f(this.scaleLoc.videoSize, texW, texH);
    gl.uniform2f(this.scaleLoc.canvasSize, cw, ch);
    gl.uniform1f(this.scaleLoc.sharp, this.scalingMode === "smooth" ? 0 : 1);
    gl.drawArrays(gl.TRIANGLES, 0, 6);
  }

  /** CRT-tier pass: video texture → `fbo` (null = canvas), one draw. The
   *  shader does its own source-space filtering, so no scaling pre-pass. */
  private _drawCrt(fbo: WebGLFramebuffer | null, w: number, h: number, p: CrtLiteParams): void {
    const gl = this.gl;
    const [texW, texH] = this._texSize();
    this._bindPass(fbo, w, h, this.texture);
    gl.useProgram(this.crtProgram);
    const l = this.crtLoc;
    gl.uniform1i(l.tex, 0);
    gl.uniform2f(l.videoSize, texW, texH);
    gl.uniform2f(l.canvasSize, w, h);
    gl.uniform3f(l.scan, p.scanline, p.beamDark, p.beamBright);
    gl.uniform2f(l.mask, p.maskType, p.maskStrength);
    gl.uniform3f(l.geom, p.curvature, p.vignette, p.boost);
    gl.drawArrays(gl.TRIANGLES, 0, 6);
  }

  // ── CRT Deluxe ─────────────────────────────────────────────────────

  /** CRT-tier pass → offscreen, optional ghost accumulation, then the
   *  Deluxe post pass → canvas. Returns false when Deluxe cannot run. */
  private _drawDeluxe(cw: number, ch: number, s: CrtDeluxeSettings): boolean {
    const d = this._ensureDeluxe();
    if (!d) return false;
    const gl = this.gl;

    if (this._sizeTarget(d.lite, cw, ch)) d.accumFresh = true;
    this._drawCrt(d.lite.fbo, cw, ch, deluxeLiteParams(s));

    let src = d.lite.tex;
    const mixFactor = ghostMix(s);
    if (mixFactor < 0.999) {
      const read = d.accum[d.accumRead];
      const write = d.accum[1 - d.accumRead];
      if (this._sizeTarget(read, cw, ch)) d.accumFresh = true;
      this._sizeTarget(write, cw, ch);
      this._bindPass(write.fbo, cw, ch, read.tex);
      gl.activeTexture(gl.TEXTURE1);
      gl.bindTexture(gl.TEXTURE_2D, d.lite.tex);
      gl.useProgram(d.blend);
      gl.uniform1i(d.blendLoc.accum, 0);
      gl.uniform1i(d.blendLoc.current, 1);
      // A stale accumulator must not bleed in: take the current frame whole.
      gl.uniform1f(d.blendLoc.ghost, d.accumFresh ? 1 : mixFactor);
      gl.drawArrays(gl.TRIANGLES, 0, 6);
      d.accumFresh = false;
      d.accumRead = 1 - d.accumRead;
      src = write.tex;
    } else {
      d.accumFresh = true;
    }

    const u = deluxePostUniforms(s);
    const [, texH] = this._texSize();
    this._bindPass(null, cw, ch, src);
    gl.useProgram(d.post);
    const l = d.postLoc;
    gl.uniform1i(l.tex, 0);
    gl.uniform2f(l.resolution, cw, ch);
    gl.uniform1f(l.time, (performance.now() - this._t0) / 1000);
    gl.uniform1f(l.details, u.details);
    gl.uniform1f(l.destruction, u.destruction);
    gl.uniform4f(l.fx0, ...u.fx0);
    gl.uniform4f(l.fx1, ...u.fx1);
    gl.uniform1f(l.blurPx, Math.max(1, (ch / Math.max(texH, 1)) * 0.5));
    gl.uniform1f(l.flickerHz, u.flickerHz);
    gl.drawArrays(gl.TRIANGLES, 0, 6);
    return true;
  }

  /** Compile the Deluxe programs and create its targets on first use. */
  private _ensureDeluxe(): DeluxeState | null {
    if (this._deluxe) return this._deluxe;
    if (this._deluxeFailed) return null;
    const gl = this.gl;
    try {
      const post = compileProgram(gl, NOFLIP_VERTEX, CRT_DELUXE_POST_FRAGMENT);
      const blend = compileProgram(gl, NOFLIP_VERTEX, CRT_DELUXE_BLEND_FRAGMENT);
      const lite = this._createTarget();
      const a0 = this._createTarget();
      const a1 = this._createTarget();
      if (!lite || !a0 || !a1) {
        gl.deleteProgram(post);
        gl.deleteProgram(blend);
        for (const t of [lite, a0, a1]) if (t) this._deleteTarget(t);
        this._deluxeFailed = true;
        return null;
      }
      const loc = (p: WebGLProgram, n: string) => gl.getUniformLocation(p, n);
      this._deluxe = {
        post,
        blend,
        postLoc: {
          tex: loc(post, "u_texture"),
          resolution: loc(post, "u_resolution"),
          time: loc(post, "u_time"),
          details: loc(post, "u_details"),
          destruction: loc(post, "u_destruction"),
          fx0: loc(post, "u_fx0"),
          fx1: loc(post, "u_fx1"),
          blurPx: loc(post, "u_blur_px"),
          flickerHz: loc(post, "u_flicker_hz"),
        },
        blendLoc: {
          accum: loc(blend, "u_accum"),
          current: loc(blend, "u_current"),
          ghost: loc(blend, "u_ghost_factor"),
        },
        lite,
        accum: [a0, a1],
        accumRead: 0,
        accumFresh: true,
      };
      return this._deluxe;
    } catch (e) {
      console.warn("Renderer: CRT Deluxe unavailable —", e);
      this._deluxeFailed = true;
      return null;
    }
  }

  /** A framebuffer with a 1×1 RGBA8 colour texture (sized on first use),
   *  or null when the framebuffer is incomplete. LINEAR filtering: the post
   *  pass samples it at warped, sub-pixel positions. */
  private _createTarget(): RenderTarget | null {
    const gl = this.gl;
    const fbo = gl.createFramebuffer();
    const tex = gl.createTexture();
    if (!fbo || !tex) return null;
    gl.bindTexture(gl.TEXTURE_2D, tex);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0);
    const ok = gl.checkFramebufferStatus(gl.FRAMEBUFFER) === gl.FRAMEBUFFER_COMPLETE;
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    const t = { fbo, tex, w: 1, h: 1 };
    if (!ok) {
      this._deleteTarget(t);
      return null;
    }
    return t;
  }

  /** Resize a target's storage; returns true when it was reallocated. */
  private _sizeTarget(t: RenderTarget, w: number, h: number): boolean {
    if (t.w === w && t.h === h) return false;
    const gl = this.gl;
    gl.bindTexture(gl.TEXTURE_2D, t.tex);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, w, h, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
    t.w = w;
    t.h = h;
    return true;
  }

  private _deleteTarget(t: RenderTarget): void {
    this.gl.deleteFramebuffer(t.fbo);
    this.gl.deleteTexture(t.tex);
  }

  /** Release all WebGL resources held by this renderer and force-lose the
   *  context.
   *
   *  Browsers cap the number of live WebGL contexts (Chrome ≈ 16) and
   *  force-lose the oldest past the limit, so every watch-page visit that
   *  constructs a `Renderer` without disposing it eventually starts dropping
   *  contexts and holds GPU memory until non-deterministic GC. Call this
   *  from view teardown (`destroy()`), alongside `decoder.free()`.
   *  Safe to call multiple times. */
  dispose(): void {
    const gl = this.gl;
    // Before the GL teardown: a live ResizeObserver keeps the canvas's parent
    // reachable and would keep calling back into a disposed renderer.
    this._resizeObserver?.disconnect();
    this._resizeObserver = null;
    this._observedParent = null;
    this._fitCache = null;
    gl.deleteProgram(this.mainProgram);
    gl.deleteProgram(this.scaleProgram);
    gl.deleteProgram(this.crtProgram);
    if (this._deluxe) {
      const d = this._deluxe;
      gl.deleteProgram(d.post);
      gl.deleteProgram(d.blend);
      for (const t of [d.lite, ...d.accum]) this._deleteTarget(t);
      this._deluxe = null;
    }
    gl.deleteBuffer(this._posBuf);
    gl.deleteBuffer(this._texBuf);
    gl.deleteVertexArray(this.vao);
    gl.deleteTexture(this.texture);
    gl.getExtension("WEBGL_lose_context")?.loseContext();
  }
}

function compileProgram(gl: WebGL2RenderingContext, vs: string, fs: string): WebGLProgram {
  const vShader = compileShader(gl, gl.VERTEX_SHADER, vs);
  const fShader = compileShader(gl, gl.FRAGMENT_SHADER, fs);
  const prog = gl.createProgram()!;
  gl.attachShader(prog, vShader);
  gl.attachShader(prog, fShader);
  gl.linkProgram(prog);
  // Shaders are no longer referenced after linking — release them, otherwise
  // every compiled program leaks two shader objects until context loss.
  gl.deleteShader(vShader);
  gl.deleteShader(fShader);
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
    throw new Error(`Program link error: ${gl.getProgramInfoLog(prog)}`);
  }
  return prog;
}

function compileShader(gl: WebGL2RenderingContext, type: number, source: string): WebGLShader {
  const shader = gl.createShader(type)!;
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    throw new Error(`Shader compile error: ${gl.getShaderInfoLog(shader)}`);
  }
  return shader;
}
