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
import { buildDetailsOverlayHTML } from "zmbc-web-player-shared/details-overlay";
import { escapeHtml } from "zmbc-web-player-shared/dom";
import { navigate } from "./router";
import { generateThumbnailGrid, getGridCell, type ThumbnailGrid } from "zmbc-web-player-shared/thumbnail-grid";
import { markWatched } from "zmbc-web-player-shared/user-preferences";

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
        <span class="logo-3d">lowres</span>
        <span class="logo-sub">${import.meta.env.VITE_SITE_TITLE}</span>
        <span class="watch-title" title="${escapeHtml(name)}">${escapeHtml(name)}</span>
        <a href="#/studio?url=${encodeURIComponent(url)}" class="studio-btn-header" title="Edit video metadata">✏️ Edit</a>
        <a href="#/about" class="nav-link" style="margin-left:auto">ℹ️ About</a>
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
            <div class="scrubber-preview-cell" id="scrubber-preview-cell">
              <canvas id="scrubber-preview-canvas"></canvas>
              <div id="scrubber-preview-grid" class="scrubber-preview-grid"></div>
            </div>
            <span id="scrubber-preview-label" class="scrubber-preview-label">Frame 0</span>
          </div>
        </div>
        <span id="info" class="frame-info">Frame 0 / 0</span>
        <label for="volume" class="volume-label" id="volume-label" title="Volume">🔊</label>
        <input type="range" id="volume" class="volume-slider" min="0" max="1" step="0.05" value="1" title="Volume">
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

  /** Pre-generated 160×120 AVIF thumbnail grid for instant scrubber previews. */
  private _thumbGrid: ThumbnailGrid | null = null;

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
    // Pin viewport to the header's max dimensions so multi-res files
    // don't cause the canvas to resize between GOPs of different sizes.
    this.renderer.setViewport(this.header.width, this.header.height);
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

    // Mark this video as watched in user preferences.
    markWatched(this.url);

    // Generate thumbnail grid in the background (fire-and-forget).
    this._generateThumbnailGrid();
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

    // Volume slider
    const volumeSlider = getEl<HTMLInputElement>("volume");
    const volumeLabel = getEl<HTMLElement>("volume-label");
    volumeSlider.addEventListener("input", () => {
      const v = parseFloat(volumeSlider.value);
      this.audio.volume = v;
      volumeLabel.textContent = v < 0.01 ? "🔇" : v < 0.4 ? "🔉" : "🔊";
    });

    // Details overlay toggle (button + F1)
    const btnInfo = getEl<HTMLButtonElement>("btn-info");
    btnInfo.addEventListener("click", () => this.toggleDetails());

    // Scrubber preview — YouTube-style thumbnail on hover
    const scrubberWrapper = document.getElementById("scrubber-wrapper");
    if (scrubberWrapper) {
      const preview = document.getElementById("scrubber-preview") as HTMLElement;
      const previewCanvas = document.getElementById("scrubber-preview-canvas") as HTMLCanvasElement;
      const previewGrid = document.getElementById("scrubber-preview-grid") as HTMLElement;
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

        // ── Grid path: instant CSS clip from pre-built AVIF grid ──────────
        const grid = this._thumbGrid;
        if (grid) {
          const cell = getGridCell(grid, frame);
          if (cell) {
            previewGrid.style.display = "block";
            previewCanvas.style.display = "none";
            previewGrid.style.backgroundImage = `url("${grid.dataUrl}")`;
            previewGrid.style.backgroundPosition = `-${cell.x}px -${cell.y}px`;
            previewGrid.style.backgroundSize = `${grid.cols * grid.cellW}px ${grid.rows * grid.cellH}px`;
            previewGrid.style.width = `${grid.cellW}px`;
            previewGrid.style.height = `${grid.cellH}px`;
            return;
          }
        }

        // ── Fallback path: per-hover WASM decode ───────────────────────────
        previewGrid.style.display = "none";
        previewCanvas.style.display = "block";

        if (this._previewTimer) clearTimeout(this._previewTimer);
        this._previewTimer = setTimeout(async () => {
          if (!this.header || !pctx) return;
          try {
            const dec = await this.decoder.decodeFrameAt(frame);
            if (!this._previewTimer) return;

            const previewW = 160;
            const previewH = Math.round(dec.height * (previewW / dec.width));
            previewCanvas.width = previewW;
            previewCanvas.height = previewH;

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
            // Ignore decode errors.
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

    const viewport = document.getElementById("viewport");
    const viewportRect = viewport?.getBoundingClientRect();
    const vpW = viewportRect ? Math.round(viewportRect.width) : 0;
    const vpH = viewportRect ? Math.round(viewportRect.height) : 0;

    el.innerHTML = buildDetailsOverlayHTML({
      header: h,
      dimW,
      dimH,
      frameCount: this.decoder.frameCount,
      streaming: this.decoder.streaming,
      decoderLabel: this.hasWorker ? "Web Worker" : "Main thread",
      vpW,
      vpH,
      totalGopBlocks: this.decoder.totalGopBlocks,
      currentGopBlock: this.decoder.currentGopBlock,
      currentGopStartFrame: this.decoder.currentGopStartFrame,
      currentGopFrameCount: this.decoder.currentGopFrameCount,
      decodeTimes: this._decodeTimes,
      frameQueueLen: this.decoder.frameQueueLength,
      nextQueueLen: this.decoder.nextQueueLength,
      cacheHit: this.decoder.lastFrameCacheHit,
      hasCachedAudio: this.audio.hasCachedBuffer,
      cachedAudioDuration: this.audio.cachedBufferDuration,
      audioContextState: this.audio.contextState,
      audioSourceActive: this.audio.hasActiveSource,
    });
  }

  /** Generate the thumbnail grid in the background. */
  private async _generateThumbnailGrid(): Promise<void> {
    try {
      this._thumbGrid = await generateThumbnailGrid(this.decoder);
      // Status badge: show grid stats when done.
      const grid = this._thumbGrid;
      if (grid) {
        setStatus(`${this.decoder.streaming ? "Streaming (range-request)" : "Loaded"} · ${grid.thumbCount} thumbnails`);
      }
    } catch {
      // Grid generation failed silently — scrubber falls back to per-frame decode.
    }
  }

  /** Clean up the WatchApp — cancel animation and release audio. */
  destroy(): void {
    this.playing = false;
    cancelAnimationFrame(this.animId);
    this.audio.close();
    this._thumbGrid = null;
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
