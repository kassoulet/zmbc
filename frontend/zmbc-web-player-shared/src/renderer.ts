/**
 * WebGL renderer with nearest-neighbor sampling, viewport scaling modes
 * (padding / integer+smooth) and CRT preset passthrough.
 */
import {
  CRTPreset,
  CRT_VERTEX,
  crtFragmentShader,
  NEAREST_FRAGMENT,
  NEAREST_VERTEX,
  NOFLIP_VERTEX,
  ScalingMode,
  scalingFragmentShader,
} from "./shaders";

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

export class Renderer {
  private gl: WebGL2RenderingContext;
  private mainProgram: WebGLProgram;
  /** CRT programs keyed by preset name. */
  private crtPrograms: Map<string, WebGLProgram> = new Map();
  /** Scaling programs keyed by `${mode}:${variant}` — variant is `direct`
   *  (video texture → canvas, uses NEAREST_VERTEX) or `fbo` (video texture
   *  → intermediate framebuffer, uses NOFLIP_VERTEX so the intermediate
   *  matches the video texture's orientation for the CRT pass). */
  private scalingPrograms: Map<string, WebGLProgram> = new Map();
  private scalingTexLocs: Map<string, WebGLUniformLocation> = new Map();
  private scalingVideoSizeLocs: Map<string, WebGLUniformLocation> = new Map();
  private scalingCanvasSizeLocs: Map<string, WebGLUniformLocation> = new Map();
  /** Intermediate framebuffer + texture: the scaling pass renders here when
   *  a fractional scaling mode is combined with a CRT preset, so the CRT
   *  scanlines/masks land on output pixels (a canvas-sized image sampled
   *  1:1) instead of shimmering on a fractionally-sampled video texture. */
  private _scaleFbo: WebGLFramebuffer | null = null;
  private _scaleTex: WebGLTexture | null = null;
  private _scaleTexW = 0;
  private _scaleTexH = 0;
  /** Set once when the FBO is verified complete; if it can't be created
   *  the renderer falls back to a direct scaling draw (CRT skipped). */
  private _fboReady = false;
  /** True once the FBO has been attempted. Guards against re-creating
   *  (and leaking) a framebuffer on every draw when creation keeps
   *  failing. */
  private _fboAttempted = false;
  /** Cached `u_texture` uniform location for the main program. Fetching
   *  it on every `draw()` (i.e. every rendered frame) is wasted work —
   *  the location is program-invariant. ROADMAP audit (finding 9c). */
  private mainTexLoc: WebGLUniformLocation;
  /** Cached `u_texture` uniform locations for the CRT programs, keyed by
   *  preset name. Symmetric with [`Renderer.mainTexLoc`]. */
  private crtTexLocs: Map<string, WebGLUniformLocation> = new Map();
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
   *  dimensions skip the GPU reallocation (see `uploadFrame`). ROADMAP . */
  private _texW = 0;
  /** Height (px) of the most recent texture upload. Symmetric with
   *  [`Renderer._texW`]. ROADMAP . */
  private _texH = 0;

  /** Memoized result of [`Renderer._fitSize`], in device pixels.
   *
   *  Computing it reads `getComputedStyle(parent)` and `parent.clientWidth`,
   *  both of which flush pending style and layout. That ran once per rendered
   *  frame (RPI.md §3.4) to recompute a value that only moves when the parent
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

  public crtPreset: CRTPreset = "off";
  /** Viewport scaling mode: `padding` keeps the classic integer-scaled,
   *  letterboxed canvas; `two-pass` fills the whole viewport with a
   *  fractional scale. Defaults to `two-pass` (Sharp Bilinear); the player
   *  overrides it from the saved preference. Changing it re-fits the canvas
   *  on the next draw. */
  public scalingMode: ScalingMode = "two-pass";

  constructor(canvas: HTMLCanvasElement) {
    // Context attributes are a bandwidth decision, not a cosmetic one, on a
    // tiled memory-bound GPU (RPI.md §3.2):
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

    // Compile all CRT preset programs at load time.
    for (const preset of ["scanline", "shadow-mask", "aperture-grille", "phosphor-rgb"] as CRTPreset[]) {
      const fs = crtFragmentShader(preset);
      if (fs) {
        const prog = compileProgram(gl, CRT_VERTEX, fs);
        this.crtPrograms.set(preset, prog);
      }
    }

    // Compile the scaling-mode programs (direct + FBO variants).
    for (const mode of ["two-pass"] as const) {
      const fs = scalingFragmentShader(mode);
      if (!fs) continue;
      for (const variant of ["direct", "fbo"] as const) {
        const vs = variant === "direct" ? NEAREST_VERTEX : NOFLIP_VERTEX;
        const key = `${mode}:${variant}`;
        const prog = compileProgram(gl, vs, fs);
        this.scalingPrograms.set(key, prog);
        this.scalingTexLocs.set(key, gl.getUniformLocation(prog, "u_texture")!);
        this.scalingVideoSizeLocs.set(key, gl.getUniformLocation(prog, "u_videoSize")!);
        this.scalingCanvasSizeLocs.set(key, gl.getUniformLocation(prog, "u_canvasSize")!);
      }
    }

    // Cache `u_texture` uniform locations once per program (not per frame).
    this.mainTexLoc = gl.getUniformLocation(this.mainProgram, "u_texture")!;
    for (const [preset, prog] of this.crtPrograms) {
      this.crtTexLocs.set(preset, gl.getUniformLocation(prog, "u_texture")!);
    }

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

  /** Upload RGBA pixel data and draw. WebGL's `texImage2D` reallocates
   *  the GPU-side storage automatically when the dimensions differ from
   *  the prior upload — that's the multi-res path: a 32×32 GOP
   *  followed by a 16×16 GOP reuses the same texture handle, the driver
   *  resizes the underlying memory. ROADMAP .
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
    // Same dimensions as the last upload → overwrite the existing storage
    // instead of respecifying it. `texImage2D` reallocates the texture's
    // GPU-side storage every call; `texSubImage2D` writes into what is
    // already there. For a single-resolution file — the overwhelming
    // majority — that is every frame after the first. This is the
    // optimization `_texW`/`_texH` were introduced for and, until RPI.md
    // §3.3, never actually performed.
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
   *  scaling mode (ROADMAP ). */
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
   *  3, 2, 3, 2 device rows tall (ROADMAP ). So the scale math below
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
    if (this.scalingMode === "padding") {
      // Padding mode letterboxes an integer-scaled canvas; the 0.75 viewport
      // cap keeps the player controls below visible on full-window layouts.
      // The floor() runs on device pixels, so the scale it picks is the
      // magnification actually reaching the screen. At fractional DPR that
      // costs size — 384×272 in a 960×680 device box takes 2×, not 2.5× —
      // which is the trade "crisp" exists to make.
      const maxH =
        (parent ? Math.min(avail.h, window.innerHeight * 0.75) : 0) * dpr;
      let scale = Math.floor(Math.min(maxW / this.videoW, maxH / this.videoH));
      if (scale < 1) scale = 1;
      return { w: this.videoW * scale, h: this.videoH * scale };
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
    const scale = Math.min(maxWCapped / this.videoW, maxH / this.videoH);
    if (!Number.isFinite(scale) || scale <= 0) {
      return { w: this.videoW, h: this.videoH };
    }
    return {
      w: Math.max(1, Math.round(this.videoW * scale)),
      h: Math.max(1, Math.round(this.videoH * scale)),
    };
  }

  /** Reconcile the canvas backing store with the parent's current size,
   *  resizing (and clearing) it when the integer scale changed.
   *
   *  IMPORTANT: this must run BEFORE any GL draw calls. Assigning
   *  `canvas.width`/`canvas.height` clears the drawing buffer, so doing it
   *  after `drawArrays` wipes the frame that was just rendered — the canvas
   *  stays blank until the next draw (invisible during playback, persistent
   *  while paused). ROADMAP audit (finding 7). */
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

    const crtProg = this.crtPrograms.get(this.crtPreset);

    // `padding` always draws one tap. A fractional mode does too whenever the
    // canvas happens to land on an exact integer multiple of the texture, in
    // which case the sharp-bilinear shader provably degenerates to NEAREST —
    // see `_isIntegerScale`. Both take the cheap path.
    if (this.scalingMode === "padding" || (!crtProg && this._isIntegerScale(cw, ch))) {
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      gl.viewport(0, 0, cw, ch);
      gl.bindVertexArray(this.vao);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, this.texture);

      if (crtProg) {
        gl.useProgram(crtProg);
        gl.uniform1i(this.crtTexLocs.get(this.crtPreset)!, 0);
      } else {
        gl.useProgram(this.mainProgram);
        gl.uniform1i(this.mainTexLoc, 0);
      }

      gl.drawArrays(gl.TRIANGLES, 0, 6);
      gl.bindVertexArray(null);
      return;
    }

    // Fractional scaling modes fill the viewport. With a CRT preset the
    // scaling pass goes through the canvas-sized intermediate framebuffer
    // first (CRT effects then land on output pixels); without a preset the
    // scaling shader draws straight to the canvas.
    if (crtProg && this._renderScaleToFbo(cw, ch)) {
      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      gl.viewport(0, 0, cw, ch);
      gl.bindVertexArray(this.vao);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, this._scaleTex!);
      gl.useProgram(crtProg);
      gl.uniform1i(this.crtTexLocs.get(this.crtPreset)!, 0);
      gl.drawArrays(gl.TRIANGLES, 0, 6);
    } else {
      this._drawScaleDirect(cw, ch);
    }
    gl.bindVertexArray(null);
  }

  /** True when the canvas is an exact, equal integer multiple of the texture
   *  on both axes — the case where the sharp-bilinear shader does four
   *  texture taps to produce what one tap would.
   *
   *  Why the outputs are identical, not merely similar: with `cw = texW * s`
   *  and `ch = texH * s` for the same integer `s`, the shader's own
   *  `s = floor(min(cw/texW, ch/texH))` recovers that `s`, so `intermediate`
   *  equals the canvas size. The centre of output pixel *(i, j)* then maps to
   *  `ipos = v_uv * intermediate - 0.5 = (i, j)` exactly, making `f` zero and
   *  `b0 == b1`; all four taps read the same texel and both `mix`es return it
   *  unchanged. That texel is `floor((i, j) / s)` — the nearest-neighbour
   *  source pixel. So this is a pure fragment-cost saving with no visual
   *  difference (RPI.md §3.1).
   *
   *  Both axes are checked even though `_fitSize` scales the viewport by a
   *  single factor: a multi-res GOP whose aspect differs from the viewport's
   *  gets different ratios against the canvas (the canvas keeps the
   *  *viewport's* aspect, not the texture's), and there the equality genuinely
   *  fails. Excludes factors below 1 — a downscale is a different sampling
   *  problem and keeps the full shader. */
  private _isIntegerScale(cw: number, ch: number): boolean {
    const texW = this._texW || this.videoW;
    const texH = this._texH || this.videoH;
    if (texW <= 0 || texH <= 0) return false;
    const sx = cw / texW;
    return sx >= 1 && Number.isInteger(sx) && sx === ch / texH;
  }

  /** Draw the video texture to the canvas with the current scaling shader
   *  (no intermediate framebuffer). */
  private _drawScaleDirect(cw: number, ch: number): void {
    const gl = this.gl;
    const prog = this.scalingPrograms.get(`${this.scalingMode}:direct`)!;
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.viewport(0, 0, cw, ch);
    gl.bindVertexArray(this.vao);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this.texture);
    gl.useProgram(prog);
    gl.uniform1i(this.scalingTexLocs.get(`${this.scalingMode}:direct`)!, 0);
    gl.uniform2f(
      this.scalingVideoSizeLocs.get(`${this.scalingMode}:direct`)!,
      this._texW || this.videoW,
      this._texH || this.videoH,
    );
    gl.uniform2f(this.scalingCanvasSizeLocs.get(`${this.scalingMode}:direct`)!, cw, ch);
    gl.drawArrays(gl.TRIANGLES, 0, 6);
  }

  /** Render the scaled video into the canvas-sized intermediate framebuffer
   *  (CRT-on-fractional path). Returns false when the FBO could not be
   *  created — the caller then falls back to a direct scaling draw. */
  private _renderScaleToFbo(cw: number, ch: number): boolean {
    const gl = this.gl;
    if (!this._fboReady) {
      if (this._fboAttempted) return false; // init failed before — don't retry/leak
      if (!this._initScaleFbo()) return false;
    }
    if (this._scaleTexW !== cw || this._scaleTexH !== ch) {
      this._scaleTexW = cw;
      this._scaleTexH = ch;
      gl.bindTexture(gl.TEXTURE_2D, this._scaleTex!);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, cw, ch, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
    }
    const prog = this.scalingPrograms.get(`${this.scalingMode}:fbo`)!;
    gl.bindFramebuffer(gl.FRAMEBUFFER, this._scaleFbo);
    gl.viewport(0, 0, cw, ch);
    gl.bindVertexArray(this.vao);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this.texture);
    gl.useProgram(prog);
    gl.uniform1i(this.scalingTexLocs.get(`${this.scalingMode}:fbo`)!, 0);
    gl.uniform2f(
      this.scalingVideoSizeLocs.get(`${this.scalingMode}:fbo`)!,
      this._texW || this.videoW,
      this._texH || this.videoH,
    );
    gl.uniform2f(this.scalingCanvasSizeLocs.get(`${this.scalingMode}:fbo`)!, cw, ch);
    gl.drawArrays(gl.TRIANGLES, 0, 6);
    return true;
  }

  /** Create the intermediate framebuffer + texture and verify it is
   *  complete. Textures are attached with a 1×1 RGBA8 allocation and
   *  resized to the canvas on first use. */
  private _initScaleFbo(): boolean {
    const gl = this.gl;
    this._fboAttempted = true;
    this._scaleFbo = gl.createFramebuffer();
    this._scaleTex = gl.createTexture();
    if (!this._scaleFbo || !this._scaleTex) return false;
    gl.bindTexture(gl.TEXTURE_2D, this._scaleTex);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.bindFramebuffer(gl.FRAMEBUFFER, this._scaleFbo);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, this._scaleTex, 0);
    const status = gl.checkFramebufferStatus(gl.FRAMEBUFFER);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    this._fboReady = status === gl.FRAMEBUFFER_COMPLETE;
    return this._fboReady;
  }

  /** Release all WebGL resources held by this renderer and force-lose the
   *  context.
   *
   *  Browsers cap the number of live WebGL contexts (Chrome ≈ 16) and
   *  force-lose the oldest past the limit, so every watch-page visit that
   *  constructs a `Renderer` without disposing it eventually starts dropping
   *  contexts and holds GPU memory until non-deterministic GC. Call this
   *  from view teardown (`destroy()`), alongside `decoder.free()`.
   *  Safe to call multiple times. ROADMAP audit (finding 2). */
  dispose(): void {
    const gl = this.gl;
    // Before the GL teardown: a live ResizeObserver keeps the canvas's parent
    // reachable and would keep calling back into a disposed renderer.
    this._resizeObserver?.disconnect();
    this._resizeObserver = null;
    this._observedParent = null;
    this._fitCache = null;
    gl.deleteProgram(this.mainProgram);
    for (const prog of this.crtPrograms.values()) {
      gl.deleteProgram(prog);
    }
    this.crtPrograms.clear();
    this.crtTexLocs.clear();
    for (const prog of this.scalingPrograms.values()) {
      gl.deleteProgram(prog);
    }
    this.scalingPrograms.clear();
    this.scalingTexLocs.clear();
    this.scalingVideoSizeLocs.clear();
    this.scalingCanvasSizeLocs.clear();
    if (this._scaleFbo) gl.deleteFramebuffer(this._scaleFbo);
    if (this._scaleTex) gl.deleteTexture(this._scaleTex);
    this._scaleFbo = null;
    this._scaleTex = null;
    this._fboReady = false;
    this._fboAttempted = false;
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
