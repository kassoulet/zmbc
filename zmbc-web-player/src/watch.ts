/**
 * Watch view — single-capture player with basic transport controls.
 *
 * Details overlay: shows video metadata AND live performance stats
 * (decode time, FPS) in a single panel toggled by ℹ️ / F1. The separate
 * "Stats for nerds" overlay has been absorbed into details.
 */

import { Decoder, HeaderInfo } from "zmbc-web-player-shared/decoder";
import { Renderer } from "zmbc-web-player-shared/renderer";
import { CRTPreset } from "zmbc-web-player-shared/shaders";
import { AudioPlayer } from "zmbc-web-player-shared/audio";
import { gopAudioOffset } from "zmbc-web-player-shared/audio-sync";
import { escapeHtml } from "zmbc-web-player-shared/dom";
import { navigate } from "./router";

/** How many decode-time samples to keep for the rolling FPS estimate. */
const TIMING_WINDOW = 120;

export function renderWatch(container: HTMLElement, url: string): void {
  const rawName = url.split("/").pop() || url;
  let name: string;
  try {
    name = decodeURIComponent(rawName);
  } catch {
    name = rawName;
  }

  container.innerHTML = `
    <div class="watch">
      <header class="watch-header">
        <button id="back" class="back-btn">← Back</button>
        <span class="logo-3d">ZMBC</span>
        <span class="logo-sub">zmbc.stream</span>
        <span class="watch-title" title="${escapeHtml(name)}">${escapeHtml(name)}</span>
        <a href="#/studio?url=${encodeURIComponent(url)}" class="studio-btn-header" title="Edit video metadata">✏️ Edit</a>
      </header>
      <div class="viewport" id="viewport">
        <canvas id="canvas"></canvas>
      </div>
      <div class="controls">
        <button id="play" class="control-btn" title="Play/Pause (Space)" aria-label="Play video">▶ Play</button>
        <button id="prev" class="control-btn" title="Previous frame (Left Arrow)" aria-label="Previous frame">◀</button>
        <button id="next" class="control-btn" title="Next frame (Right Arrow)" aria-label="Next frame">▶</button>
        <div class="scrubber-wrapper" id="scrubber-wrapper">
          <input type="range" id="scrubber" min="0" max="0" value="0" class="scrubber">
          <div class="scrubber-preview" id="scrubber-preview" style="display:none">
            <canvas id="scrubber-preview-canvas"></canvas>
            <span id="scrubber-preview-label" class="scrubber-preview-label">Frame 0</span>
          </div>
        </div>
        <span id="info" class="frame-info">Frame 0 / 0</span>
        <button id="btn-info" class="control-btn" title="Video details (F1)" aria-label="Show video details">ℹ️</button>
        <button id="fullscreen" class="control-btn" title="Toggle Fullscreen (F)" aria-label="Toggle Fullscreen">⛶</button>
        <select id="crt" class="control-select">
          <option value="off">No CRT</option>
          <option value="scanline">Scanline</option>
          <option value="shadow-mask">Shadow Mask</option>
          <option value="aperture-grille">Aperture Grille</option>
          <option value="phosphor-rgb">Phosphor RGB</option>
        </select>
      </div>
      <div class="kbd-hints">
        <span>Space: Play/Pause</span>
        <span>← →: Step</span>
        <span>F: Fullscreen</span>
        <span>F1: Details</span>
      </div>
      <div id="status" class="status">Loading…</div>
      <div id="details-overlay" class="details-overlay" style="display:none"></div>
    </div>
  `;

  document.getElementById("back")!.addEventListener("click", () => navigate("/"));

  // Clean up any previous WatchApp instance before creating a new one.
  // Uses the `__watchCleanup` callback (main.ts route handler calls it for
  // route-navigation cleanup; this handles same-route re-entry, e.g. user
  // clicks from one watch URL to another without going through the router).
  if ((container as any).__watchCleanup) {
    (container as any).__watchCleanup();
  }

  const canvas = document.getElementById("canvas") as HTMLCanvasElement;
  const renderer = new Renderer(canvas);
  const decodeWorker = new Worker(
    new URL("./decode-worker.ts", import.meta.url),
    { type: "module" },
  );
  const decoder = new Decoder(decodeWorker);
  const app = new WatchApp(decoder, renderer, url, container, true);
  (container as any).__watchCleanup = () => app.destroy();
  app.init().catch((e) => setStatus(`Error: ${e.message}`));
}

class WatchApp {
  private playing = false;
  private currentFrame = 0;
  private lastFrameTime = 0;
  private animId = 0;
  private header: HeaderInfo | null = null;
  private audio = new AudioPlayer();
  /** Guards against concurrent `showFrame` calls during playback.
   *  Since `showFrame` awaits network + WASM decode, multiple
   *  `requestAnimationFrame` callbacks can fire during a single
   *  decode, causing a race on the Decoder's streaming state
   *  (`_cumulativeFrameCount`, `_currentBlockIndex`, `_frameQueue`).
   *  When set, `loop()` skips the frame and tries again next cycle. */
  private _decodingFrame = false;

  /** Debounce timer for scrubber preview decode. */
  private _previewTimer: ReturnType<typeof setTimeout> | null = null;

  /** Whether the decoder is backed by a Web Worker. */
  private hasWorker: boolean;
  private container: HTMLElement;

  // ── Decode-performance tracking (live stats in details overlay) ───

  /** Rolling window of frame decode latencies (ms). */
  private _decodeTimes: number[] = [];

  constructor(
    private decoder: Decoder,
    private renderer: Renderer,
    private url: string,
    container: HTMLElement,
    hasWorker?: boolean,
  ) {
    this.hasWorker = hasWorker ?? false;
    this.container = container;
  }

  /** Details overlay visible? */
  private detailsVisible = false;

  async init(): Promise<void> {
    await this.decoder.initWasm();
    this.header = await this.decoder.loadStreaming(this.url);
    const fc = this.decoder.frameCount;
    const scrubber = getEl<HTMLInputElement>("scrubber");
    scrubber.max = String(fc > 0 ? fc - 1 : 0);
    scrubber.value = "0";
    this.bindEvents();
    window.addEventListener("resize", () => this.renderer.resize());
    await this.showFrame(0);
    this.renderer.resize();
    setStatus(
      this.decoder.streaming ? "Streaming (range-request)" : "Loaded"
    );
    this.updateDetailsOverlay();
  }

  private bindEvents(): void {
    const playBtn = getEl<HTMLButtonElement>("play");
    playBtn.addEventListener("click", () => this.togglePlay());

    getEl<HTMLButtonElement>("prev").addEventListener("click", () => {
      this.pause();
      this.seekTo(this.currentFrame - 1);
    });

    getEl<HTMLButtonElement>("next").addEventListener("click", () => {
      this.pause();
      this.seekTo(this.currentFrame + 1);
    });

    const scrubber = getEl<HTMLInputElement>("scrubber");
    scrubber.addEventListener("input", () => {
      this.pause();
      this.seekTo(parseInt(scrubber.value, 10));
    });

    // CRT preset selector
    const selCrt = document.getElementById("crt") as HTMLSelectElement | null;
    if (selCrt) {
      selCrt.addEventListener("change", () => {
        this.renderer.crtPreset = selCrt.value as CRTPreset;
        this.showFrame(this.currentFrame);
      });
    }

    // Fullscreen toggle
    getEl<HTMLButtonElement>("fullscreen").addEventListener("click", () => {
      if (document.fullscreenElement) {
        document.exitFullscreen();
      } else {
        document.getElementById("viewport")?.requestFullscreen();
      }
    });

    // Details overlay toggle (button + F1)
    const btnInfo = getEl<HTMLButtonElement>("btn-info");
    btnInfo.addEventListener("click", () => this.toggleDetails());

    // Scrubber preview — YouTube-style thumbnail on hover
    const scrubberWrapper = document.getElementById("scrubber-wrapper");
    if (scrubberWrapper) {
      const preview = document.getElementById("scrubber-preview") as HTMLElement;
      const previewCanvas = document.getElementById("scrubber-preview-canvas") as HTMLCanvasElement;
      const previewLabel = document.getElementById("scrubber-preview-label") as HTMLElement;
      const pctx = previewCanvas.getContext("2d");

      scrubberWrapper.addEventListener("mouseenter", () => {
        preview.style.display = "block";
      });

      scrubberWrapper.addEventListener("mousemove", (e) => {
        const rect = scrubberWrapper.getBoundingClientRect();
        const fraction = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
        const fc = this.decoder.frameCount;
        const frame = Math.round(fraction * (fc - 1));

        // Position the preview centred above the cursor.
        preview.style.left = `${fraction * 100}%`;
        previewLabel.textContent = `Frame ${frame + 1}`;

        // Debounce decode — only fire after 40 ms of stationary hover.
        if (this._previewTimer) clearTimeout(this._previewTimer);
        this._previewTimer = setTimeout(async () => {
          if (!this.header || !pctx) return;
          try {
            const dec = await this.decoder.decodeFrameAt(frame);
            // If the timer was cleared while decoding, discard.
            if (!this._previewTimer) return;

            const previewW = 160;
            const previewH = Math.round(dec.height * (previewW / dec.width));
            previewCanvas.width = previewW;
            previewCanvas.height = previewH;

            // Render at full res, then scale down to preview size.
            const tempC = document.createElement("canvas");
            tempC.width = dec.width;
            tempC.height = dec.height;
            const tempCtx = tempC.getContext("2d")!;
            const imgData = new ImageData(
              new Uint8ClampedArray(dec.pixels),
              dec.width,
              dec.height,
            );
            tempCtx.putImageData(imgData, 0, 0);
            pctx.drawImage(tempC, 0, 0, previewW, previewH);
          } catch {
            // Ignore decode errors (seek during playback, etc.).
          }
        }, 40);
      });

      scrubberWrapper.addEventListener("mouseleave", () => {
        preview.style.display = "none";
        if (this._previewTimer) {
          clearTimeout(this._previewTimer);
          this._previewTimer = null;
        }
      });
    }

    document.addEventListener("keydown", (e) => {
      switch (e.key) {
        case " ":
          e.preventDefault();
          this.togglePlay();
          break;
        case "ArrowLeft":
          e.preventDefault();
          this.pause();
          this.seekTo(this.currentFrame - 1);
          break;
        case "ArrowRight":
          e.preventDefault();
          this.pause();
          this.seekTo(this.currentFrame + 1);
          break;
        case "f":
        case "F":
          if (!e.ctrlKey && document.fullscreenElement) {
            document.exitFullscreen();
          } else if (!e.ctrlKey) {
            document.getElementById("viewport")?.requestFullscreen();
          }
          break;
        case "F1":
          e.preventDefault();
          this.toggleDetails();
          break;
      }
    });
  }

  private togglePlay(): void {
    this.playing = !this.playing;
    this.updatePlayButton();
    if (this.playing) {
      this.lastFrameTime = performance.now();
      this.loop();
    }
  }

  private pause(): void {
    this.playing = false;
    this.updatePlayButton();
  }

  private updatePlayButton(): void {
    const playBtn = getEl<HTMLButtonElement>("play");
    if (this.playing) {
      playBtn.textContent = "⏸ Pause";
      playBtn.setAttribute("aria-label", "Pause video");
    } else {
      playBtn.textContent = "▶ Play";
      playBtn.setAttribute("aria-label", "Play video");
    }
  }

  private loop(): void {
    if (!this.playing || !this.header) return;

    // Skip this frame if the previous decode is still in flight.
    // Without this guard, multiple `requestAnimationFrame` callbacks fire
    // during a single async `showFrame` (which awaits range-request + WASM
    // decode), causing concurrent mutations of the Decoder's streaming state.
    if (this._decodingFrame) {
      this.animId = requestAnimationFrame(() => this.loop());
      return;
    }

    const interval = (1000 * this.header.framerate_den) / this.header.framerate_num;
    const now = performance.now();

    if (now - this.lastFrameTime >= interval) {
      const max = this.decoder.frameCount;
      if (this.currentFrame + 1 >= max) {
        this.pause();
        return;
      }
      this.currentFrame++;
      this.lastFrameTime = now - ((now - this.lastFrameTime) % interval);
      this.showFrame(this.currentFrame).catch((e) => setStatus(`Decode error: ${e.message}`));
    }

    this.animId = requestAnimationFrame(() => this.loop());
  }

  private seekTo(frame: number): void {
    const max = this.decoder.frameCount;
    frame = Math.max(0, Math.min(max > 0 ? max - 1 : 0, frame));
    if (frame === this.currentFrame) return;
    this.currentFrame = frame;
    this.showFrame(frame).catch((e) => setStatus(`Decode error: ${e.message}`));
  }

  /** Toggle the video details overlay. */
  private toggleDetails(): void {
    this.detailsVisible = !this.detailsVisible;
    const el = document.getElementById("details-overlay");
    if (el) {
      el.style.display = this.detailsVisible ? "block" : "none";
    }
    if (this.detailsVisible) {
      this.updateDetailsOverlay();
    }
  }

  /** Rebuild the details overlay content from current decoder state + live stats. */
  private updateDetailsOverlay(): void {
    try {
      this._updateDetailsOverlayImpl();
    } catch (e: any) {
      console.warn("Details overlay render error:", e);
    }
  }

  private _updateDetailsOverlayImpl(): void {
    const el = document.getElementById("details-overlay");
    if (!el || !this.header) return;

    const h = this.header;
    const dimW = this.decoder.lastGopWidth || h.width;
    const dimH = this.decoder.lastGopHeight || h.height;

    const safeNum = (v: any, fallback: number = 0): number =>
      typeof v === "number" && !Number.isNaN(v) ? v : fallback;

    const pixelFormatLabel = (fmt: any): string => {
      fmt = safeNum(fmt);
      switch (fmt) {
        case 0x08: return "pal8 (8-bit indexed)";
        case 0x0F: return "RGB555 (15-bit)";
        case 0x10: return "RGB565 (16-bit)";
        case 0x18: return "RGB888 (24-bit)";
        case 0x20: return "XRGB8888 (32-bit)";
        default: return `0x${fmt.toString(16)}`;
      }
    };

    const audioLabel = (codec: any): string => {
      codec = safeNum(codec);
      switch (codec) {
        case 0x00: return "None";
        case 0x01: return "FLAC";
        case 0x02: return "PCM";
        case 0x03: return "Opus";
        default: return `Unknown (0x${codec.toString(16)})`;
      }
    };

    const compressionLabel = (c: any): string => {
      c = safeNum(c);
      switch (c) {
        case 0x00: return "Zlib";
        case 0x01: return "Zstd";
        default: return `Unknown (0x${c.toString(16)})`;
      }
    };

    const aspectRatioLabel = (dar: any): string => {
      dar = safeNum(dar);
      switch (dar) {
        case 0x00: return "1:1 (square pixels)";
        case 0x01: return "4:3";
        default: return `Unknown (0x${dar.toString(16)})`;
      }
    };

    const viewport = document.getElementById("viewport");
    const viewportRect = viewport?.getBoundingClientRect();
    const vpW = viewportRect ? Math.round(viewportRect.width) : 0;
    const vpH = viewportRect ? Math.round(viewportRect.height) : 0;

    // ── Live performance stats ────────────────────────────────────
    const decodeLast = this._decodeTimes.length > 0
      ? this._decodeTimes[this._decodeTimes.length - 1]
      : 0;
    let fpsEstimate = "-";
    if (this._decodeTimes.length >= 2) {
      const sum = this._decodeTimes.reduce((a, b) => a + b, 0);
      const avg = sum / this._decodeTimes.length;
      fpsEstimate = avg > 0 ? `${(1000 / avg).toFixed(1)}` : "-";
    }

    // ── Cache state ────────────────────────────────────────────
    const frameQueueLen = this.decoder.frameQueueLength;
    const nextQueueLen = this.decoder.nextQueueLength;
    const cacheHit = this.decoder.lastFrameCacheHit;

    el.innerHTML = `
      <div class="details-section">
        <div class="details-section-title">Video</div>
        <div class="details-row">
          <span class="details-label">Resolution</span>
          <span class="details-value">${dimW} × ${dimH}${h.width !== dimW || h.height !== dimH ? ` <span class="details-note">(max ${h.width}×${h.height})</span>` : ""}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Framerate</span>
          <span class="details-value">${h.framerate_num} / ${h.framerate_den} (${(h.framerate_num / h.framerate_den).toFixed(4)} Hz)</span>
        </div>
        <div class="details-row">
          <span class="details-label">Aspect ratio</span>
          <span class="details-value">${aspectRatioLabel(h.display_aspect_ratio)}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Pixel format</span>
          <span class="details-value">${pixelFormatLabel(h.pixel_format)}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Compression</span>
          <span class="details-value">${compressionLabel(h.compression)}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Audio</span>
          <span class="details-value">${h.audio_codec !== 0
            ? `${audioLabel(h.audio_codec)} · ${h.audio_channels}ch · ${h.audio_sample_rate} Hz · ${h.audio_bits_per_sample} bit`
            : "None"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Frames</span>
          <span class="details-value">${this.decoder.frameCount}</span>
        </div>
      </div>
      <div class="details-section">
        <div class="details-section-title">Stream</div>
        <div class="details-row">
          <span class="details-label">Mode</span>
          <span class="details-value">${this.decoder.streaming ? "Streaming (range-request)" : "Full-file"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Decoder</span>
          <span class="details-value">${this.hasWorker ? "Web Worker" : "Main thread"}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Viewport</span>
          <span class="details-value">${vpW} × ${vpH} px</span>
        </div>
        <div class="details-row">
          <span class="details-label">GOP Width</span>
          <span class="details-value">${dimW} px</span>
        </div>
        <div class="details-row">
          <span class="details-label">GOP Height</span>
          <span class="details-value">${dimH} px</span>
        </div>
      </div>
      ${this.decoder.totalGopBlocks > 0 ? `
      <div class="details-section">
        <div class="details-section-title">GOP</div>
        <div class="details-row">
          <span class="details-label">Block</span>
          <span class="details-value">${this.decoder.currentGopBlock + 1} / ${this.decoder.totalGopBlocks}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Frame range</span>
          <span class="details-value">${this.decoder.currentGopStartFrame + 1}–${this.decoder.currentGopStartFrame + this.decoder.currentGopFrameCount} (${this.decoder.currentGopFrameCount} frames)</span>
        </div>
      </div>
      ` : ""}
      <div class="details-section">
        <div class="details-section-title">Performance</div>
        <div class="details-row">
          <span class="details-label">Decode</span>
          <span class="details-value">${decodeLast.toFixed(1)} ms</span>
        </div>
        <div class="details-row">
          <span class="details-label">FPS (rolling)</span>
          <span class="details-value">${fpsEstimate}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Samples</span>
          <span class="details-value">${this._decodeTimes.length}</span>
        </div>
      </div>
      <div class="details-section">
        <div class="details-section-title">Cache</div>
        <div class="details-row">
          <span class="details-label">Frame buf.</span>
          <span class="details-value">${frameQueueLen}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Pre-decode</span>
          <span class="details-value">${nextQueueLen}${nextQueueLen > 0 ? ' <span class="details-note">ready</span>' : ''}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Frame cache</span>
          <span class="details-value">${cacheHit ? '<span style="color:#44aa66">✓ hit</span>' : 'miss'}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Audio FLAC</span>
          <span class="details-value">${this.audio.hasCachedBuffer ? '<span style="color:#44aa66">✓</span>' : '—'}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Buf dur.</span>
          <span class="details-value">${this.audio.cachedBufferDuration > 0 ? this.audio.cachedBufferDuration.toFixed(1) + ' s' : '—'}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Audio ctx</span>
          <span class="details-value">${this.audio.contextState ?? '—'}</span>
        </div>
        <div class="details-row">
          <span class="details-label">Audio src</span>
          <span class="details-value">${this.audio.hasActiveSource ? '<span style="color:#44aa66">active</span>' : 'idle'}</span>
        </div>
      </div>
    `;
  }

  /** Clean up the WatchApp — cancel animation and release audio. */
  destroy(): void {
    this.playing = false;
    cancelAnimationFrame(this.animId);
    this.audio.close();
    if (this._previewTimer) {
      clearTimeout(this._previewTimer);
      this._previewTimer = null;
    }
  }

  private async showFrame(index: number): Promise<void> {
    if (!this.header) return;
    this._decodingFrame = true;
    try {
      const t0 = performance.now();
      // ROADMAP use `decodeFrameAt()` to receive per-GOP dims alongside
      // the pixel buffer, so the WebGL texture + canvas can resize when the
      // underlying container's GOPs carry different dimensions (multi-res files
      // per ROADMAP §6.34 / ). `decodeFrame()` remains in the API but only
      // returns the pixel buffer — single-res callers can keep using it.
      const dec = await this.decoder.decodeFrameAt(index);
      const decodeMs = performance.now() - t0;
      this.renderer.uploadFrame(dec.pixels, dec.width, dec.height);
      getEl<HTMLInputElement>("scrubber").value = String(index);
      getEl<HTMLSpanElement>("info").textContent = `Frame ${index + 1} / ${this.decoder.frameCount}`;

      // Track decode timing for live stats in details overlay.
      this._decodeTimes.push(decodeMs);
      if (this._decodeTimes.length > TIMING_WINDOW) {
        this._decodeTimes.shift();
      }

      // Keep the details overlay live during playback.
      if (this.detailsVisible) {
        this.updateDetailsOverlay();
      }

      const audio = this.decoder.lastAudio;
      if (audio && audio.length > 0) {
        const gopStart = this.decoder.lastAudioStartFrame;
        const offset = gopAudioOffset(index, gopStart, this.header!);
        this.audio.play(audio, offset);
      }
    } finally {
      this._decodingFrame = false;
    }
  }
}

function setStatus(msg: string): void {
  const el = document.getElementById("status");
  if (el) el.textContent = msg;
}

function getEl<T extends HTMLElement>(id: string): T {
  return document.getElementById(id) as T;
}
