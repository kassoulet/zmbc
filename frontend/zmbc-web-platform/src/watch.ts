/**
 * Watch view — single-capture player with basic transport controls.
 *
 * Details overlay: shows video metadata AND live performance stats
 * (decode time, FPS) in a single panel toggled by ℹ️ / F1. The separate
 * "Stats for nerds" overlay has been absorbed into details.
 */

import { Decoder, HeaderInfo } from "zmbc-web-player-shared/decoder";
import { Renderer } from "zmbc-web-player-shared/renderer";
import { CRTPreset, ScalingMode, SCALING_MODES, scalingModeLabel } from "zmbc-web-player-shared/shaders";
import { AudioPlayer } from "zmbc-web-player-shared/audio";
import { gopAudioOffset } from "zmbc-web-player-shared/audio-sync";
import { buildDetailsOverlayHTML } from "zmbc-web-player-shared/details-overlay";
import { escapeHtml } from "zmbc-web-player-shared/dom";
import { navigate } from "./router";
import { loadManifest } from "./manifest";
import { generateThumbnailGrid, getGridCell, type ThumbnailGrid } from "zmbc-web-player-shared/thumbnail-grid";
import { markWatched, getPlayerScaling, savePlayerScaling } from "zmbc-web-player-shared/user-preferences";
import { TIMEOUT_META_SIDECAR } from "zmbc-web-player-shared/timeouts";
import { isCrtEnabled, isStudioEnabled } from "./features";

/** How many decode-time samples to keep for the rolling FPS estimate. */
const TIMING_WINDOW = 120;

/** Accept the numeric/string forms used by sidecars and catalog JSON. */
function normalizePouetId(value: unknown): number {
  const id = typeof value === "number"
    ? value
    : typeof value === "string" && /^\d+$/.test(value)
      ? Number(value)
      : 0;
  return Number.isSafeInteger(id) && id > 0 ? id : 0;
}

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
        <span class="watch-title" id="watch-title" title="${escapeHtml(name)}">${escapeHtml(name)}</span>
        <span id="watch-subtitle" class="watch-subtitle" style="display:none"></span>
        <a id="watch-pouet" class="pouet-link-header" href="#" target="_blank" rel="noopener noreferrer" hidden title="Open this production on Pouët">📝 Pouët</a>
        ${isStudioEnabled() ? `<a href="#/studio?url=${encodeURIComponent(url)}" class="studio-btn-header" title="Edit video metadata">✏️ Edit</a>` : ""}
        <a href="#/about" class="nav-link" style="margin-left:auto">ℹ️ About</a>
      </header>
      <div class="viewport" id="viewport">          <canvas id="canvas" tabindex="0" role="button" aria-label="Play video"></canvas>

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
        ${isCrtEnabled() ? `<select id="crt" class="control-select">
          <option value="off">No CRT</option>
          <option value="scanline">Scanline</option>
          <option value="shadow-mask">Shadow Mask</option>
          <option value="aperture-grille">Aperture Grille</option>
          <option value="phosphor-rgb">Phosphor RGB</option>
        </select>` : ""}
        <label for="scale" class="scale-label" title="How the low-res frame is scaled to the viewport">Scale</label>
        <select id="scale" class="control-select" title="Scaling mode">
          ${SCALING_MODES.map((m) => `<option value="${m}">${scalingModeLabel(m)}</option>`).join("")}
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
  /** PCM GOPs decoded while paused. They are retained until playback starts
   * so decode-ahead cannot silently discard the next boundary's audio. */
  private _audioGeneration = -1;
  private _pendingPcmAudio = new Map<number, {
    bytes: Uint8Array;
    startFrame: number;
    sampleRate: number;
    channels: number;
  }>();
  /** Guards against concurrent `showFrame` calls during playback.
   *  Since `showFrame` awaits network + WASM decode, multiple
   *  `requestAnimationFrame` callbacks can fire during a single
   *  decode, causing a race on the Decoder's streaming state
   *  (`_cumulativeFrameCount`, `_currentBlockIndex`, `_frameQueue`).
   *  When set, `loop()` skips the frame and tries again next cycle. */
  private _decodingFrame = false;

  /** While true, the play loop is held back until the current GOP's audio
   *  is scheduled (startup audio gate — see `_currentGopAudioAvailable`).
   *  Without this, a slow first-GOP decode lets the video run ahead of the
   *  sound and the timeline anchor silently skips the beginning of the file. */
  private _waitingForAudio = false;
  /** Timeout that force-releases the startup audio gate so a file with no
   *  (or undecodable) audio can never freeze playback. */
  private _audioGateTimer: ReturnType<typeof setTimeout> | null = null;

  /** How long to wait for the first GOP's audio before starting playback
   *  without it (a no-audio track or a failed decode must not stall video). */
  private static readonly AUDIO_START_GATE_MS = 4000;

  /** Hidden-tab audio keep-alive interval (ms). Browsers clamp background-
   *  tab timers to ~1/s regardless, which is plenty: one tick re-crosses a
   *  whole GOP block (seconds of audio) through the decoder. */
  private static readonly BG_AUDIO_KEEPALIVE_MS = 500;

  /** Timer id of the hidden-tab audio keep-alive (null when not running).
   *  While the tab is hidden, rAF is suspended so the play loop cannot
   *  advance; this timer keeps the Web Audio queue fed instead. */
  private _bgAudioTimer: ReturnType<typeof setInterval> | null = null;

  /** Pre-generated 160×120 AVIF thumbnail grid for instant scrubber previews. */
  private _thumbGrid: ThumbnailGrid | null = null;

  /** Abort controller for the in-flight thumbnail-grid generation, so
   *  `destroy()` can cancel it (its dedicated decoder is freed by
   *  `_generateThumbnailGrid`'s own `finally`). */
  private _thumbGridAbort: AbortController | null = null;

  /** Debounce timer for scrubber preview decode. */
  private _previewTimer: ReturnType<typeof setTimeout> | null = null;

  /** Whether the decoder is backed by a Web Worker. */
  private hasWorker: boolean;
  private container: HTMLElement;

  /** Bound handlers so `destroy()` can detach the window/document listeners. */
  private readonly _onResize = (): void => this.renderer.resize();
  /** Browsers may suspend Web Audio while a tab is backgrounded. Never pause
   * the player on blur/hidden; resume the context when the page is usable
   * again so losing window focus cannot become an implicit pause command. */
  private readonly _onWindowFocus = (): void => {
    this._stopBackgroundAudio();
    if (this.playing) this.audio.resume();
  };
  /** Window blur is a softer signal than tab hide, but on some platforms
   * it still throttles rAF — keep the audio pipeline fed either way. */
  private readonly _onWindowBlur = (): void => {
    if (this.playing) this._startBackgroundAudio();
  };
  private readonly _onVisibilityChange = (): void => {
    if (document.visibilityState === "visible") {
      this._stopBackgroundAudio();
      if (this.playing) this.audio.resume();
    } else if (this.playing) {
      // Hidden tabs suspend requestAnimationFrame, so the play loop — and
      // with it the decoder's decode-ahead chain feeding scheduleGop —
      // stops. Without a keep-alive the Web Audio queue drains and the
      // audio goes silent until the tab is shown again.
      this._startBackgroundAudio();
    }
  };
  private readonly _onKeydown = (e: KeyboardEvent): void => {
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
  };

  // ── Decode-performance tracking (live stats in details overlay) ───

  /** Rolling window of frame decode latencies (ms). */
  private _decodeTimes: number[] = [];
  /** Plot history: array of [gopCacheSize, bandwidthKBps, decodeMs, frameQueueLen, nextQueueLen].
   *  Kept for the performance plot canvas. Max ~300 samples (5 min @ 1 Hz).
   *  Bandwidth comes from `decoder.bandwidthEstimate` (accurate sliding-window
   *  measurement, not a cache-delta heuristic). */
  private _plotHistory: number[][] = [];
  /** Timer handle for periodic performance plot redraw. */
  private _perfPlotTimer: ReturnType<typeof requestAnimationFrame> | null = null;

  constructor(
    private decoder: Decoder,
    private renderer: Renderer,
    private url: string,
    container: HTMLElement,
    hasWorker?: boolean,
  ) {
    this.hasWorker = hasWorker ?? false;
    this.container = container;
    this.decoder.setAudioReadyCallback((audio) => {
      if (audio.generation !== this.decoder.audioGeneration) return;
      this._audioGeneration = audio.generation;
      this._pendingPcmAudio.set(audio.startFrame, audio);
      if (this.playing) {
        this.drainPendingPcmAudio();
        // Release the startup gate once the current GOP's audio is in place.
        this.tryStartPlayLoop();
      }
    });
  }

  /** Details overlay visible? */
  private detailsVisible = false;

  /** Metadata resolved from the .meta.json sidecar / catalog: the full
   *  platform list is shown as chips in the details overlay (the subtitle
   *  only joins them inline). Null until the sidecar loads. */
  private _sidecarMeta: { platforms: string[] } | null = null;

  async init(): Promise<void> {
    await this.decoder.initWasm();
    this.header = await this.decoder.loadStreaming(this.url);
    this._audioGeneration = this.decoder.audioGeneration;
    // Pin viewport to the header's max dimensions so multi-res files
    // don't cause the canvas to resize between GOPs of different sizes.
    this.renderer.setViewport(this.header.width, this.header.height);
    // Restore the user's persisted scaling mode (the canvas re-fits on the
    // next draw — the select defaults to the current renderer mode).
    this.renderer.scalingMode = getPlayerScaling() as ScalingMode;
    const selScale = document.getElementById("scale") as HTMLSelectElement | null;
    if (selScale) selScale.value = this.renderer.scalingMode;
    const fc = this.decoder.frameCount;
    const scrubber = getEl<HTMLInputElement>("scrubber");
    scrubber.max = String(fc > 0 ? fc - 1 : 0);
    scrubber.value = "0";
    this.bindEvents();
    window.addEventListener("resize", this._onResize);
    await this.showFrame(0);
    this.renderer.resize();
    setStatus(
      this.decoder.streaming ? "Streaming (range-request)" : "Loaded"
    );
    this.updateDetailsOverlay();

    // Start periodic performance monitoring (cached scrubber, plot).
    this._startPerfMonitoring();

    // Mark this video as watched in user preferences.
    markWatched(this.url);

    // Load .meta.json sidecar in the background (fire-and-forget).
    this._loadSidecar();

    // Generate thumbnail grid in the background (fire-and-forget).
    this._generateThumbnailGrid();
  }

  /** Fetch the .meta.json sidecar and update the header with metadata. */
  private async _loadSidecar(): Promise<void> {
    try {
      // Derive .meta.json URL from the .zmbc URL when possible. Direct
      // watch URLs without the conventional suffix can still resolve their
      // Pouët metadata from the catalog.
      const metaUrl = this.url.replace(/\.zmbc(?:\?.*)?$/, ".meta.json");

      // Sidecars are the preferred source, but the catalog also carries
      // Pouët metadata. Fall back to it so a missing sidecar cannot hide the
      // production link on a direct watch page.
      let meta: Record<string, unknown> = {};
      try {
        if (metaUrl !== this.url) {
          const resp = await fetch(metaUrl, {
            signal: AbortSignal.timeout(TIMEOUT_META_SIDECAR),
          });
          if (resp.ok) meta = await resp.json() as Record<string, unknown>;
        }
      } catch {
        // Continue with the catalog fallback below.
      }
      const sidecarPouetId = normalizePouetId(meta.pouet_id);
      if (sidecarPouetId === 0) {
        try {
          const manifest = await loadManifest();
          const currentUrl = new URL(this.url, window.location.href).href;
          const entry = manifest.entries.find((candidate) => {
            try {
              return new URL(candidate.url, window.location.href).href === currentUrl;
            } catch {
              return candidate.url === this.url;
            }
          });
          if (entry) meta = { ...entry, ...meta };
        } catch {
          // Catalog fallback is best-effort; the player does not depend on it.
        }
      }

      // Update header title
      const titleEl = document.getElementById("watch-title");
      if (titleEl && meta.title && typeof meta.title === "string") {
        titleEl.textContent = meta.title;
        titleEl.title = meta.title;
      }

      // Show a direct link to the matching Pouët production when the
      // catalog/sidecar carries its stable production ID.
      const pouetId = normalizePouetId(meta.pouet_id);
      const pouetLink = document.getElementById("watch-pouet") as HTMLAnchorElement | null;
      if (pouetLink && pouetId > 0) {
        pouetLink.href = `https://www.pouet.net/prod.php?which=${pouetId}`;
        pouetLink.hidden = false;
      }

      // Show subtitle with group/platform description
      const subtitleEl = document.getElementById("watch-subtitle");
      if (!subtitleEl) return;

      const parts: string[] = [];
      // A production can be credited to several groups — the catalog/sidecar
      // carries a `groups` array; fall back to the legacy `group`.
      const groups = Array.isArray(meta.groups)
        ? meta.groups.filter((g): g is string => typeof g === "string")
        : meta.group && typeof meta.group === "string"
          ? [meta.group]
          : [];
      if (groups.length > 0) parts.push(groups.join(", "));
      // A production can run on multiple platforms — the catalog/sidecar
      // carries a `platforms` array; fall back to the legacy `platform`.
      const platforms = Array.isArray(meta.platforms)
        ? meta.platforms.filter((p): p is string => typeof p === "string")
        : meta.platform && typeof meta.platform === "string"
          ? [meta.platform]
          : [];
      if (platforms.length > 0) parts.push(platforms.join(", "));
      if (meta.type && typeof meta.type === "string") parts.push(meta.type);
      // Competition + rank are the useful Pouët fields (description was
      // dropped — it only duplicated `type`).
      if (meta.compo && typeof meta.compo === "string") parts.push(meta.compo);
      if (meta.ranked != null && /^\d+$/.test(String(meta.ranked))) {
        parts.push(`rank #${meta.ranked}`);
      }

      // Keep the full platform list for the details overlay — the subtitle
      // joins them inline, the F1 overlay shows every platform as its own
      // chip. Rebuild the overlay so an open panel picks the platforms up
      // as soon as the sidecar arrives.
      this._sidecarMeta = { platforms };
      this.updateDetailsOverlay();

      if (parts.length > 0) {
        subtitleEl.textContent = parts.join(" · ");
        subtitleEl.style.display = "";
      }
    } catch {
      // Sidecar not available — fine, header stays as filename
    }
  }

  private bindEvents(): void {
    const playBtn = getEl<HTMLButtonElement>("play");
    playBtn.addEventListener("click", () => this.togglePlay());
    // Treat the rendered video surface like a native video element: clicking
    // the canvas toggles playback without requiring the transport button.
    const videoSurface = getEl<HTMLCanvasElement>("canvas");
    videoSurface.addEventListener("click", () => this.togglePlay());
    videoSurface.addEventListener("keydown", (event) => {
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        event.stopPropagation();
        this.togglePlay();
      }
    });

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

    // Scaling mode selector — re-fits the canvas and redraws the current
    // frame with the new shader, then persists the choice.
    const selScale = document.getElementById("scale") as HTMLSelectElement | null;
    if (selScale) {
      selScale.addEventListener("change", () => {
        const mode = selScale.value as ScalingMode;
        if (mode === this.renderer.scalingMode) return;
        this.renderer.scalingMode = mode;
        savePlayerScaling(mode);
        this.renderer.resize();
        this.showFrame(this.currentFrame).catch((e) => setStatus(`Decode error: ${e.message}`));
      });
    }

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
          // The streaming decoder's state machine is NOT re-entrant, and this
          // fallback shares `this.decoder` with playback/seek (`showFrame`).
          // Two guards close BOTH directions of the race:
          //   1. If a playback/seek decode is already in flight, skip the
          //      hover preview — the next `mousemove` re-arms the timer.
          //   2. Claim `_decodingFrame` for the duration of this preview
          //      decode (cleared in `finally`) so the play loop's own
          //      `_decodingFrame` guard also skips — otherwise a rAF tick
          //      inside this (long, streaming far-seek) decode would start a
          //      concurrent showFrame on the same decoder. Same bug class as
          //      the thumbnail-grid race; the grid path above is the primary
          //      one, this fallback only runs while the grid is still
          //      generating or failed.
          if (this._decodingFrame) return;
          this._decodingFrame = true;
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
          } finally {
            this._decodingFrame = false;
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

    document.addEventListener("keydown", this._onKeydown);
    window.addEventListener("focus", this._onWindowFocus);
    window.addEventListener("blur", this._onWindowBlur);
    document.addEventListener("visibilitychange", this._onVisibilityChange);
  }

  private togglePlay(): void {
    this.playing = !this.playing;
    this.updatePlayButton();
    if (this.playing) {
      // Resume audio from wherever pause() suspended it (mid-GOP
      // pause/resume stays in sync with the frame). If this is the first
      // play after loading, schedule the active GOP immediately; later GOPs
      // arrive through the decoder's audio-ready callback.
      this.audio.resume();
      this.scheduleCurrentPcmAudio();
      this.drainPendingPcmAudio();
      // The current GOP's audio may still be decoding (typical right after a
      // load or seek on large GOPs). If so, gate frame advancement until it
      // lands (loop() idles, the audio-ready callback releases via
      // tryStartPlayLoop(), and a timeout is the fallback for files whose
      // audio never arrives). Without the gate the video runs ahead of the
      // sound and the timeline anchor silently skips the beginning.
      if (!this._currentGopAudioAvailable()) {
        this._waitingForAudio = true;
        this._audioGateTimer = setTimeout(() => this.forceReleaseAudioGate(), WatchApp.AUDIO_START_GATE_MS);
      }
      this.startPlayLoop();
    } else {
      // Space / Play button is the PRIMARY pause path — suspend the
      // AudioContext here too, or the current GOP's audio keeps playing out
      // (see OPUS-REVIEW finding 3). `pause()` also covers the arrow-key /
      // prev / next / scrubber paths.
      this._stopBackgroundAudio();
      this.audio.pause();
      this._waitingForAudio = false;
      if (this._audioGateTimer !== null) {
        clearTimeout(this._audioGateTimer);
        this._audioGateTimer = null;
      }
    }
  }

  /** True when the audio covering the current frame has been decoded and is
   *  available to schedule (or the file has no audio track at all). */
  private _currentGopAudioAvailable(): boolean {
    if (!this.header || this.header.audio_codec === 0) return true;
    if (
      this.decoder.lastAudioPcm &&
      this.decoder.lastAudio &&
      this.decoder.lastAudio.length > 0 &&
      this.decoder.lastAudioStartFrame <= this.currentFrame
    ) {
      return true;
    }
    // A future decode-ahead result may have replaced lastAudio before the
    // current GOP's own audio; the pending map still holds it.
    for (const a of this._pendingPcmAudio.values()) {
      if (a.startFrame <= this.currentFrame) return true;
    }
    return false;
  }

  /** Start (or restart) the play loop. Does NOT clear the audio gate — the
   *  loop idles while `_waitingForAudio` is set, so callers must release the
   *  gate explicitly (via `tryStartPlayLoop` or `forceReleaseAudioGate`). */
  private startPlayLoop(): void {
    this.lastFrameTime = performance.now();
    this.loop();
  }

  // ── Hidden-tab audio keep-alive ─────────────────────────────────────
  //
  // Browsers suspend requestAnimationFrame in hidden tabs, so the play
  // loop — and with it `showFrame` → `decoder.refreshPrefetch()` and the
  // whole decode-ahead chain — stops advancing. The Web Audio clock keeps
  // running, so the already-scheduled GOPs play out and then the queue
  // runs dry: silence until the tab is shown again. The keep-alive timer
  // advances the video position to wherever the audio clock already is
  // (AudioPlayer.mediaPosition), re-crossing GOP blocks through
  // decodeFrameAt — each crossing fires the audio-ready callback, which
  // schedules that GOP's PCM on the timeline — so audio keeps flowing in
  // the background and the picture is already at the right spot when the
  // user returns.

  private _startBackgroundAudio(): void {
    if (this._bgAudioTimer !== null || !this.header) return;
    this._bgAudioTimer = setInterval(
      () => this._backgroundAudioTick(),
      WatchApp.BG_AUDIO_KEEPALIVE_MS,
    );
  }

  private _stopBackgroundAudio(): void {
    if (this._bgAudioTimer !== null) {
      clearInterval(this._bgAudioTimer);
      this._bgAudioTimer = null;
    }
  }

  private _backgroundAudioTick(): void {
    if (!this.playing || !this.header) {
      this._stopBackgroundAudio();
      return;
    }
    // A far-target decode is not re-entrant with an in-flight showFrame
    // (same race the `_decodingFrame` guard protects in loop()); skip and
    // try again next tick.
    if (this._decodingFrame) return;
    const pos = this.audio.mediaPosition;
    const max = this.decoder.frameCount;
    if (pos !== null && max > 0) {
      const fps = this.header.framerate_num / this.header.framerate_den;
      const target = Math.min(max - 1, Math.max(0, Math.floor(pos * fps)));
      if (target > this.currentFrame) {
        this.currentFrame = target;
        this.showFrame(target, true).catch((e) => setStatus(`Decode error: ${e.message}`));
      }
      // EOF reached while hidden: no more GOPs to decode or schedule — stop
      // the keep-alive (loop() pauses at end-of-file when the tab becomes
      // visible again; nothing to keep feeding here).
      if (this.currentFrame >= max - 1 && pos * fps >= max - 1) {
        this._stopBackgroundAudio();
        return;
      }
    }
    // Keep the fetch + decode-ahead chain warm even when the audio clock
    // is behind (e.g. a stalled first-GOP decode) or absent (no audio).
    if (this.decoder.streaming) this.decoder.refreshPrefetch();
    this.drainPendingPcmAudio();
    this.scheduleCurrentPcmAudio();
  }

  /** Clear the audio gate + its timeout. */
  private releaseAudioGate(): void {
    this._waitingForAudio = false;
    if (this._audioGateTimer !== null) {
      clearTimeout(this._audioGateTimer);
      this._audioGateTimer = null;
    }
  }

  /** Force-release the gate (timeout fallback) and resume the loop. */
  private forceReleaseAudioGate(): void {
    this.releaseAudioGate();
    this.startPlayLoop();
  }

  /** Called from the audio-ready callback: release the startup audio gate
   *  once the current GOP's audio has been scheduled. */
  private tryStartPlayLoop(): void {
    if (!this.playing || !this._waitingForAudio) return;
    if (!this._currentGopAudioAvailable()) return;
    this.releaseAudioGate();
    this.startPlayLoop();
  }

  private pause(): void {
    this.playing = false;
    this.updatePlayButton();
    this._stopBackgroundAudio();
    // Suspend the AudioContext — otherwise the current GOP's audio keeps
    // playing out (up to a full GOP, ~10 s at the default 500-frame GOP)
    // after the video pauses. See OPUS-REVIEW finding 3.
    this.audio.pause();
    this._waitingForAudio = false;
    if (this._audioGateTimer !== null) {
      clearTimeout(this._audioGateTimer);
      this._audioGateTimer = null;
    }
  }

  private updatePlayButton(): void {
    const playBtn = getEl<HTMLButtonElement>("play");
    if (this.playing) {
      playBtn.textContent = "⏸ Pause";
      playBtn.setAttribute("aria-label", "Pause video");
      getEl<HTMLCanvasElement>("canvas").setAttribute("aria-label", "Pause video");
    } else {
      playBtn.textContent = "▶ Play";
      playBtn.setAttribute("aria-label", "Play video");
      getEl<HTMLCanvasElement>("canvas").setAttribute("aria-label", "Play video");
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

    // While the audio gate is up (startup or a seek made while playing),
    // hold the CURRENT frame: advancing the video ahead of the sound would
    // make the timeline anchor skip the beginning of the new position. The
    // chain stays alive; the audio-ready callback (or the gate timeout)
    // calls startPlayLoop() to resume advancing.
    if (this._waitingForAudio) {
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
      this.showFrame(this.currentFrame, true).catch((e) => setStatus(`Decode error: ${e.message}`));
    }

    this.animId = requestAnimationFrame(() => this.loop());
  }

  private seekTo(frame: number): void {
    const max = this.decoder.frameCount;
    frame = Math.max(0, Math.min(max > 0 ? max - 1 : 0, frame));
    if (frame === this.currentFrame) return;
    this.audio.resetTimeline();
    this._pendingPcmAudio.clear();
    this.currentFrame = frame;
    // A seek made while playing must not let the video run ahead of the
    // seek target's audio (same anchor-skip problem as startup).
    if (this.playing && !this._currentGopAudioAvailable()) {
      this._waitingForAudio = true;
      this._audioGateTimer = setTimeout(() => this.forceReleaseAudioGate(), WatchApp.AUDIO_START_GATE_MS);
    }
    this.showFrame(frame).catch((e) => setStatus(`Decode error: ${e.message}`));
  }

  private drainPendingPcmAudio(): void {
    if (!this.header) return;
    const pending = [...this._pendingPcmAudio.values()].sort((a, b) => a.startFrame - b.startFrame);
    this._pendingPcmAudio.clear();
    for (const audio of pending) {
      this.audio.scheduleGop(audio.bytes, audio.startFrame, this.header, {
        sampleRate: audio.sampleRate,
        channels: audio.channels,
        audioKey: `${audio.startFrame}:${audio.bytes.byteLength}:pcm`,
        playbackFrame: this.currentFrame,
      });
    }
  }

  /** Schedule the PCM belonging to the currently decoded GOP when playback
   * starts after an initial paused load. */
  private scheduleCurrentPcmAudio(): void {
    const audio = this.decoder.lastAudio;
    if (!this.header || !this.decoder.lastAudioPcm || !audio || audio.length === 0) return;
    this.audio.scheduleGop(audio, this.decoder.lastAudioStartFrame, this.header, {
      sampleRate: this.decoder.lastAudioSampleRate,
      channels: this.decoder.lastAudioChannels,
      audioKey: `${this.decoder.lastAudioStartFrame}:${audio.byteLength}:pcm`,
      playbackFrame: this.currentFrame,
    });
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
      platforms: this._sidecarMeta?.platforms ?? [],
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
      gopCacheSize: this.decoder.gopCacheSize,
      gopCacheBytes: this.decoder.gopCacheBytes,
      prefetchQueueLen: this.decoder.prefetchQueueLength,
      decodedQueueBytes: this.decoder.decodedQueueBytes,
      bgDecodesLaunched: this.decoder.backgroundDecodesLaunched,
      bgDecodesSkipped: this.decoder.backgroundDecodesSkipped,
      totalDecodedBlocks: this.decoder.totalDecodedBlocks,
      bandwidthEstimate: this.decoder.bandwidthEstimate,
    });

    // Redraw the performance plot whenever the overlay is rebuilt.
    this._drawPerfPlot();
  }

  /** Start periodic performance monitoring: collect plot samples, draw
   *  cached scrubber regions, and redraw the performance plot canvas.
   *  Runs at 2 Hz via setInterval to keep overhead low. */
  private _startPerfMonitoring(): void {
    // Collect first sample immediately.
    this._collectPlotSample();

    // Schedule periodic sampling and redraws at 2 Hz.
    // Uses setInterval instead of requestAnimationFrame because these
    // operations require layout queries (getBoundingClientRect) and
    // canvas redraws that don't need to sync with the display refresh.
    this._perfPlotTimer = window.setInterval(() => {
      if (!this.header) return;
      this._collectPlotSample();
      this._drawCachedScrubber();
      this._drawPerfPlot();
    }, 500);
  }

  /** Collect a performance data sample and push to plot history.
   *  Bandwidth comes from `decoder.bandwidthEstimate` which tracks
   *  actual Range-request completed bytes over a 2-second sliding
   *  window — not a heuristic based on GOP cache delta. */
  private _collectPlotSample(): void {
    if (!this.decoder.streaming) return;

    const decodeMs = this._decodeTimes.length > 0
      ? this._decodeTimes[this._decodeTimes.length - 1]
      : 0;

    this._plotHistory.push([
      this.decoder.gopCacheSize,
      this.decoder.bandwidthEstimate / 1024, // KB/s
      decodeMs,
      this.decoder.frameQueueLength,
      this.decoder.nextQueueLength,
    ]);

    // Keep max ~300 samples (5 min @ 1 Hz, 2.5 min @ 2 Hz).
    if (this._plotHistory.length > 300) {
      this._plotHistory.shift();
    }
  }

  /** Draw cached GOP regions on the scrubber track as colored segments.
   *  Creates or reuses a background canvas element inside the scrubber wrapper.
   *  The canvas sits behind the native range input and gets drawn with
   *  accent-colored bars where GOP blocks are cached in the raw-buffer. */
  private _drawCachedScrubber(): void {
    if (!this.decoder.streaming || !this.header) return;

    const wrapper = document.getElementById("scrubber-wrapper");
    if (!wrapper) return;

    // Find or create the cache-overlay canvas.
    let overlay = wrapper.querySelector(".scrubber-cache-overlay") as HTMLCanvasElement | null;
    if (!overlay) {
      overlay = document.createElement("canvas");
      overlay.className = "scrubber-cache-overlay";
      overlay.style.position = "absolute";
      overlay.style.top = "50%";
      overlay.style.left = "0";
      overlay.style.right = "0";
      overlay.style.height = "4px";
      overlay.style.transform = "translateY(-50%)";
      overlay.style.pointerEvents = "none";
      overlay.style.zIndex = "1";
      overlay.style.borderRadius = "2px";
      wrapper.insertBefore(overlay, wrapper.firstChild);
    }

    const rect = wrapper.getBoundingClientRect();
    const w = Math.max(1, Math.round(rect.width));
    const h = 4;
    if (overlay.width !== w || overlay.height !== h) {
      overlay.width = w;
      overlay.height = h;
    }

    const ctx = overlay.getContext("2d");
    if (!ctx) return;

    // Clear.
    ctx.clearRect(0, 0, w, h);

    const ranges = this.decoder.cachedBlockRanges;
    if (ranges.length === 0) return;

    const totalBlocks = this.decoder.totalGopBlocks;
    if (totalBlocks <= 0) return;

    // Draw a thin accent bar for each cached GOP block.
    ctx.fillStyle = "rgba(212, 148, 58, 0.6)";
    for (const r of ranges) {
      const x = (r.blockIndex / totalBlocks) * w;
      const bw = Math.max(2, w / totalBlocks);
      ctx.fillRect(Math.round(x), 0, Math.round(bw), h);
    }

    // Highlight the currently-active GOP block.
    const curBlock = this.decoder.currentGopBlock;
    ctx.fillStyle = "rgba(212, 148, 58, 0.9)";
    const cx = (curBlock / totalBlocks) * w;
    const cbw2 = Math.max(2, w / totalBlocks);
    ctx.fillRect(Math.round(cx), 0, Math.round(cbw2), h);
  }

  /** Draw the performance plot on the perf-plot canvas in the details overlay.
   *  Shows three metrics over time: GOP cache size (green area), bandwidth
   *  (blue line), and decode time (orange line). */
  private _drawPerfPlot(): void {
    const canvas = document.getElementById("perf-plot-canvas") as HTMLCanvasElement | null;
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const w = canvas.width;
    const h = canvas.height;
    const data = this._plotHistory;
    if (data.length < 2) {
      ctx.clearRect(0, 0, w, h);
      ctx.fillStyle = "rgba(255,255,255,0.15)";
      ctx.font = "10px monospace";
      ctx.textAlign = "center";
      ctx.fillText("Collecting data…", w / 2, h / 2 + 3);
      return;
    }

    ctx.clearRect(0, 0, w, h);

    // Compute max values for normalization.
    let maxCache = 0;
    let maxBW = 0;
    let maxDecode = 0;
    for (const s of data) {
      if (s[0] > maxCache) maxCache = s[0];
      if (s[1] > maxBW) maxBW = s[1];
      if (s[2] > maxDecode) maxDecode = s[2];
    }
    if (maxCache === 0) maxCache = 1;
    if (maxBW === 0) maxBW = 1;
    if (maxDecode === 0) maxDecode = 1;

    const plotW = w - 2;
    const plotH = h - 2;
    const pad = 1;

    // ── Cache size (green area) ──
    ctx.beginPath();
    ctx.moveTo(pad, pad + plotH);
    for (let i = 0; i < data.length; i++) {
      const x = pad + (i / (data.length - 1)) * plotW;
      const y = pad + plotH - (data[i][0] / maxCache) * plotH;
      ctx.lineTo(x, y);
    }
    ctx.lineTo(pad + plotW, pad + plotH);
    ctx.closePath();
    ctx.fillStyle = "rgba(68, 170, 102, 0.15)";
    ctx.fill();

    // ── Bandwidth (blue line) ──
    ctx.beginPath();
    for (let i = 0; i < data.length; i++) {
      const x = pad + (i / (data.length - 1)) * plotW;
      const y = pad + plotH - (data[i][1] / maxBW) * plotH;
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    }
    ctx.strokeStyle = "rgba(110, 190, 240, 0.8)";
    ctx.lineWidth = 1.5;
    ctx.stroke();

    // ── Decode time (orange line) ──
    ctx.beginPath();
    for (let i = 0; i < data.length; i++) {
      const x = pad + (i / (data.length - 1)) * plotW;
      const y = pad + plotH - (data[i][2] / maxDecode) * plotH;
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    }
    ctx.strokeStyle = "rgba(212, 148, 58, 0.8)";
    ctx.lineWidth = 1.5;
    ctx.stroke();

    // ── Labels ──
    ctx.fillStyle = "rgba(255,255,255,0.2)";
    ctx.font = "8px monospace";
    ctx.textAlign = "left";
    ctx.fillText(`cache:${maxCache}`, 2, 8);
    ctx.textAlign = "right";
    ctx.fillText(`bw:${maxBW.toFixed(0)}K`, w - 2, 8);
    ctx.textAlign = "left";
    ctx.fillText(`dec:${maxDecode.toFixed(0)}ms`, 2, h - 2);
  }

  /** Generate the thumbnail grid in the background.
   *
   *  Uses a DEDICATED `Decoder` instance (own worker + own streaming state)
   *  rather than `this.decoder`. The streaming state machine
   *  (`decodeFrameStreaming`: `_currentBlockIndex`, `_frameQueue`,
   *  `_nextQueue`, prefetch pipeline) is NOT re-entrant — the grid decodes
   *  ~51 far-flung frames across the whole file, and interleaving those with
   *  playback's sequential `showFrame()` calls corrupts the shared state. A
   *  mid-flight reset from a far seek leaves `_decodingFrame` set and the
   *  rAF loop spinning forever — the "click Play and nothing happens" bug.
   *  A separate instance keeps playback and thumbnail generation fully
   *  independent. browse.ts uses the same per-card dedicated decoder.
   */
  private async _generateThumbnailGrid(): Promise<void> {
    this._thumbGridAbort?.abort();
    const abort = new AbortController();
    this._thumbGridAbort = abort;

    const gridWorker = new Worker(
      new URL("./decode-worker.ts", import.meta.url),
      { type: "module" },
    );
    const gridDecoder = new Decoder(gridWorker);
    try {
      await gridDecoder.initWasm();
      await gridDecoder.loadStreaming(this.url);
      this._thumbGrid = await generateThumbnailGrid(gridDecoder, abort.signal);
      // Status badge: show grid stats when done.
      const grid = this._thumbGrid;
      if (grid) {
        setStatus(`${this.decoder.streaming ? "Streaming (range-request)" : "Loaded"} · ${grid.thumbCount} thumbnails`);
      }
    } catch {
      // Grid generation failed silently — scrubber falls back to per-frame decode.
    } finally {
      // Free the dedicated decoder's WASM and terminate its worker.
      gridDecoder.free();
      if (this._thumbGridAbort === abort) this._thumbGridAbort = null;
    }
  }

  /** Clean up the WatchApp — cancel animation and release audio. */
  destroy(): void {
    this.playing = false;
    this._pendingPcmAudio.clear();
    this._waitingForAudio = false;
    if (this._audioGateTimer !== null) {
      clearTimeout(this._audioGateTimer);
      this._audioGateTimer = null;
    }
    cancelAnimationFrame(this.animId);
    this._stopBackgroundAudio();
    // Detach the window/document listeners FIRST so no handler can fire
    // mid-teardown while the renderer and decoder are being disposed.
    window.removeEventListener("resize", this._onResize);
    window.removeEventListener("focus", this._onWindowFocus);
    window.removeEventListener("blur", this._onWindowBlur);
    document.removeEventListener("visibilitychange", this._onVisibilityChange);
    document.removeEventListener("keydown", this._onKeydown);
    if (this._perfPlotTimer !== null) {
      clearInterval(this._perfPlotTimer);
      this._perfPlotTimer = null;
    }
    this._pendingPcmAudio.clear();
    this.audio.close();
    // Release the WebGL context — wasm-bindgen objects aren't the only
    // thing that isn't GC'd: browsers cap live WebGL contexts and force-lose
    // the oldest past the limit, so every watch visit that skips this leaks
    // a context and its GPU memory. See OPUS-REVIEW finding 2.
    this.renderer.dispose();
    this._thumbGrid = null;
    if (this._previewTimer) {
      clearTimeout(this._previewTimer);
      this._previewTimer = null;
    }
    // Cancel thumbnail-grid generation (its dedicated decoder is freed by
    // the generator's own `finally`).
    this._thumbGridAbort?.abort();
    this._thumbGridAbort = null;
    // Free the WASM decoder (and its decode worker) — wasm-bindgen objects
    // aren't GC'd by JS, so without this every watch visit leaks the
    // decoder's full-file buffer clone and decode state.
    this.decoder.free();
  }

  /** @param sequential True only when the playback loop is advancing to the
   *   next frame. Lets `AudioPlayer` keep the running source instead of
   *   inferring "sequential vs seek" from wall-clock spacing, which
   *   misfires once frames take longer than 50 ms (CPU throttling). */
  private async showFrame(index: number, sequential = false): Promise<void> {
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

      // Only start audio while playing. Frame-stepping / scrubbing while
      // paused must stay silent — starting a new source per step would
      // audibly play every GOP crossed (see OPUS-REVIEW finding 3).
      const audio = this.decoder.lastAudio;
      if (this.playing && !dec.audioPcm && audio && audio.length > 0) {
        const gopStart = this.decoder.lastAudioStartFrame;
        const offset = gopAudioOffset(index, gopStart, this.header!);
        this.audio.play(
          audio,
          offset,
          dec.audioPcm
            ? {
                sequential,
                pcm: { sampleRate: dec.audioSampleRate ?? this.header!.audio_sample_rate, channels: dec.audioChannels ?? this.header!.audio_channels },
                audioKey: `${this.decoder.lastAudioStartFrame}:${audio.byteLength}:pcm`,
              }
            : { sequential, audioKey: `${this.decoder.lastAudioStartFrame}:${audio.byteLength}:compressed` },
        );
      }
      // Refresh the prefetch pipeline during playback to ensure the
      // next GOP block's fetch+decode starts well before the current
      // frame queue is exhausted. This mitigates GOP-boundary hiccups.
      if (this.decoder.streaming) {
        this.decoder.refreshPrefetch();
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
