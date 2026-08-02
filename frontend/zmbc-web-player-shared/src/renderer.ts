/**
 * WebGL renderer with nearest-neighbor sampling and CRT preset passthrough.
 */
import { CRTPreset, CRT_VERTEX, crtFragmentShader, NEAREST_FRAGMENT, NEAREST_VERTEX } from "./shaders";

export class Renderer {
  private gl: WebGL2RenderingContext;
  private mainProgram: WebGLProgram;
  /** CRT programs keyed by preset name. */
  private crtPrograms: Map<string, WebGLProgram> = new Map();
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
   *  dimensions can skip the implicit GPU reallocation. ROADMAP . */
  private _texW = 0;
  /** Height (px) of the most recent texture upload. Symmetric with
   *  [`Renderer._texW`]. ROADMAP . */
  private _texH = 0;

  public crtPreset: CRTPreset = "off";

  constructor(canvas: HTMLCanvasElement) {
    const gl = canvas.getContext("webgl2", { antialias: false, preserveDrawingBuffer: false });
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

    // Texcoord buffer (only used by main program)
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
    this._texW = uploadW;
    this._texH = uploadH;

    gl.bindTexture(gl.TEXTURE_2D, this.texture);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, uploadW, uploadH, 0, gl.RGBA, gl.UNSIGNED_BYTE, pixels);

    this.draw();
  }

  /** Resize canvas to fit parent while preserving integer scale. */
  resize(): void {
    this._reconcileCanvasSize();
    this.draw();
  }

  /** Compute the integer-scaled canvas size that fits the parent element.
   *  Shared by [`Renderer.resize`] and [`Renderer.draw`] so the scale math
   *  lives in exactly one place. Returns the target (w, h). */
  private _fitSize(): { w: number; h: number } {
    const parent = this.canvas.parentElement;
    const maxW = parent ? parent.clientWidth : 0;
    const maxH = parent ? Math.min(parent.clientHeight, window.innerHeight * 0.75) : 0;
    let scale = Math.floor(Math.min(maxW / this.videoW, maxH / this.videoH));
    if (scale < 1) scale = 1;
    return { w: this.videoW * scale, h: this.videoH * scale };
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
    const { w, h } = this._fitSize();
    if (this.canvas.width !== w || this.canvas.height !== h) {
      this.canvas.width = w;
      this.canvas.height = h;
      this.canvas.style.width = `${w}px`;
      this.canvas.style.height = `${h}px`;
    }
  }

  private draw(): void {
    // Reconcile the canvas size first — resizing clears the drawing buffer,
    // so it must never happen after the frame is rendered (see
    // `_reconcileCanvasSize`).
    this._reconcileCanvasSize();
    const gl = this.gl;
    const cw = this.canvas.width;
    const ch = this.canvas.height;

    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.viewport(0, 0, cw, ch);
    gl.bindVertexArray(this.vao);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this.texture);

    const crtProg = this.crtPrograms.get(this.crtPreset);
    if (crtProg) {
      gl.useProgram(crtProg);
      gl.uniform1i(this.crtTexLocs.get(this.crtPreset)!, 0);
    } else {
      gl.useProgram(this.mainProgram);
      gl.uniform1i(this.mainTexLoc, 0);
    }

    gl.drawArrays(gl.TRIANGLES, 0, 6);
    gl.bindVertexArray(null);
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
    gl.deleteProgram(this.mainProgram);
    for (const prog of this.crtPrograms.values()) {
      gl.deleteProgram(prog);
    }
    this.crtPrograms.clear();
    this.crtTexLocs.clear();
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
