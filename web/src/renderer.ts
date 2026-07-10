/**
 * WebGL renderer with nearest-neighbor sampling and CRT preset passthrough.
 */
import { CRTPreset, CRT_VERTEX, crtFragmentShader, NEAREST_FRAGMENT, NEAREST_VERTEX } from "./shaders";

export class Renderer {
  private gl: WebGL2RenderingContext;
  private mainProgram: WebGLProgram;
  /** CRT programs keyed by preset name. */
  private crtPrograms: Map<string, WebGLProgram> = new Map();
  private texture: WebGLTexture;
  private vao: WebGLVertexArrayObject;
  private canvas: HTMLCanvasElement;
  private videoW = 0;
  private videoH = 0;
  /** Display aspect ratio from header: 0 = square, 1 = 4:3 (non-square pixels). */
  private displayAspectRatio = 0;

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

    // VAO for fullscreen quad
    this.vao = gl.createVertexArray()!;
    gl.bindVertexArray(this.vao);

    const posBuf = gl.createBuffer()!;
    gl.bindBuffer(gl.ARRAY_BUFFER, posBuf);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([
      -1, -1,  1, -1,  1,  1,
      -1, -1,  1,  1, -1,  1,
    ]), gl.STATIC_DRAW);

    // Position attribute — both programs use a_pos at location 0.
    // We just set attribute 0 (both shaders use location 0).

    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);

    // Texcoord buffer (only used by main program)
    const texBuf = gl.createBuffer()!;
    gl.bindBuffer(gl.ARRAY_BUFFER, texBuf);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([
      0, 1,  1, 1,  1, 0,
      0, 1,  1, 0,  0, 0,
    ]), gl.STATIC_DRAW);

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

  /** Set the display aspect ratio for non-square pixel correction. */
  setDisplayAspectRatio(ratio: number): void {
    this.displayAspectRatio = ratio;
    this.resize();
  }

  /** Compute pixel aspect ratio correction factor.
   *  PAR 4:3 means display stretches to 4:3 — for 320x200 this gives 5/6. */
  private get pixelWidthFactor(): number {
    if (this.displayAspectRatio !== 1) return 1;
    return (4 / 3) / (this.videoW / this.videoH);
  }

  /** Upload RGBA pixel data and draw. */
  uploadFrame(pixels: Uint8Array, width: number, height: number): void {
    const gl = this.gl;

    this.videoW = width;
    this.videoH = height;

    gl.bindTexture(gl.TEXTURE_2D, this.texture);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, pixels);

    this.draw();
  }

  /** Resize canvas to fit parent while preserving integer scale and PAR. */
  resize(): void {
    if (this.videoW === 0 || this.videoH === 0) return;

    const parent = this.canvas.parentElement!;
    const maxW = parent.clientWidth;
    const maxH = Math.min(parent.clientHeight, window.innerHeight * 0.75);

    const displayW = this.videoW * this.pixelWidthFactor;
    const displayH = this.videoH;

    let scale = Math.floor(Math.min(maxW / displayW, maxH / displayH));
    if (scale < 1) scale = 1;

    this.canvas.width = Math.round(displayW * scale);
    this.canvas.height = displayH * scale;
    this.canvas.style.width = `${this.canvas.width}px`;
    this.canvas.style.height = `${this.canvas.height}px`;

    this.draw();
  }

  private draw(): void {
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
      gl.uniform1i(gl.getUniformLocation(crtProg, "u_texture")!, 0);
    } else {
      gl.useProgram(this.mainProgram);
      gl.uniform1i(gl.getUniformLocation(this.mainProgram, "u_texture")!, 0);
    }

    gl.drawArrays(gl.TRIANGLES, 0, 6);
    gl.bindVertexArray(null);

    // Auto-resize canvas for integer scaling with PAR correction.
    const parent = this.canvas.parentElement!;
    const maxW = parent.clientWidth;
    const maxH = Math.min(parent.clientHeight, window.innerHeight * 0.75);
    const displayW = this.videoW * this.pixelWidthFactor;
    const displayH = this.videoH;
    let scale = Math.floor(Math.min(maxW / displayW, maxH / displayH));
    if (scale < 1) scale = 1;
    const w = Math.round(displayW * scale);
    const h = displayH * scale;
    if (cw !== w || ch !== h) {
      this.canvas.width = w;
      this.canvas.height = h;
      this.canvas.style.width = `${w}px`;
      this.canvas.style.height = `${h}px`;
    }
  }
}

function compileProgram(gl: WebGL2RenderingContext, vs: string, fs: string): WebGLProgram {
  const vShader = compileShader(gl, gl.VERTEX_SHADER, vs);
  const fShader = compileShader(gl, gl.FRAGMENT_SHADER, fs);
  const prog = gl.createProgram()!;
  gl.attachShader(prog, vShader);
  gl.attachShader(prog, fShader);
  gl.linkProgram(prog);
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
