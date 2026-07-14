/**
 * Watch view — single-capture player with basic transport controls.
 */

import { Decoder, HeaderInfo } from "zmbc-web-player-shared/decoder";
import { Renderer } from "zmbc-web-player-shared/renderer";
import { CRTPreset } from "zmbc-web-player-shared/shaders";
import { navigate } from "./router";

// ── Audio ─────────────────────────────────────────────────────────────

class AudioPlayer {
  private ctx: AudioContext | null = null;
  private _src: AudioBufferSourceNode | null = null;
  private _cachedBuffer: AudioBuffer | null = null;
  private _cachedKey: string | null = null;

  private ensureCtx(): AudioContext {
    if (!this.ctx) this.ctx = new AudioContext();
    return this.ctx;
  }

  play(flacBytes: Uint8Array, offsetSeconds: number = 0): void {
    const ctx = this.ensureCtx();
    if (ctx.state === "suspended") {
      ctx.resume();
    }

    const key = `${flacBytes.byteOffset}:${flacBytes.byteLength}`;
    const useCached = this._cachedKey === key && this._cachedBuffer !== null;

    const playBuffer = (ab: AudioBuffer) => {
      if (this._src) {
        try { this._src.stop(); } catch { }
        this._src = null;
      }
      const src = ctx.createBufferSource();
      src.buffer = ab;
      src.connect(ctx.destination);
      this._src = src;
      src.start(0, offsetSeconds);
    };

    if (useCached) {
      playBuffer(this._cachedBuffer!);
      return;
    }

    const buf = flacBytes.buffer.slice(
      flacBytes.byteOffset,
      flacBytes.byteOffset + flacBytes.byteLength,
    ) as ArrayBuffer;
    ctx.decodeAudioData(buf)
      .then((ab) => {
        this._cachedBuffer = ab;
        this._cachedKey = key;
        playBuffer(ab);
      })
      .catch(() => {});
  }

  close(): void {
    this._src = null;
    this._cachedBuffer = null;
    this._cachedKey = null;
    this.ctx?.close();
    this.ctx = null;
  }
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
        <span class="watch-title" title="${escapeHtml(name)}">${escapeHtml(name)}</span>
      </header>
      <div class="viewport" id="viewport">
        <canvas id="canvas"></canvas>
      </div>
      <div class="controls">
        <button id="play" class="control-btn">▶ Play</button>
        <button id="prev" class="control-btn">◀</button>
        <button id="next" class="control-btn">▶</button>
        <input type="range" id="scrubber" min="0" max="0" value="0" class="scrubber">
        <span id="info" class="frame-info">Frame 0 / 0</span>
        <button id="fullscreen" class="control-btn" title="Fullscreen (F)">⛶</button>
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
      </div>
      <div id="status" class="status">Loading…</div>
    </div>
  `;

  document.getElementById("back")!.addEventListener("click", () => navigate("/"));

  const canvas = document.getElementById("canvas") as HTMLCanvasElement;
  const renderer = new Renderer(canvas);
  const decoder = new Decoder();
  const app = new WatchApp(decoder, renderer, url);
  app.init().catch((e) => setStatus(`Error: ${e.message}`));
}

class WatchApp {
  private playing = false;
  private currentFrame = 0;
  private lastFrameTime = 0;
  private animId = 0;
  private header: HeaderInfo | null = null;
  private audio = new AudioPlayer();

  constructor(
    private decoder: Decoder,
    private renderer: Renderer,
    private url: string,
  ) {}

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
          if (document.fullscreenElement) {
            document.exitFullscreen();
          } else {
            document.getElementById("viewport")?.requestFullscreen();
          }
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
    getEl<HTMLButtonElement>("play").textContent = this.playing ? "⏸ Pause" : "▶ Play";
  }

  private loop(): void {
    if (!this.playing || !this.header) return;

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

  /** Compute the time offset (seconds) into the GOP audio for frame
   *  `index` relative to the GOP's first frame. */
  private gopAudioOffset(frame: number, gopStart: number): number {
    const h = this.header!;
    if (h.audio_sample_rate === 0 || h.framerate_num === 0) return 0;
    const relFrame = frame - gopStart;
    if (relFrame <= 0) return 0;
    const samples = Math.floor(
      (h.audio_sample_rate * h.framerate_den * relFrame) / h.framerate_num,
    );
    return samples / h.audio_sample_rate;
  }

  private async showFrame(index: number): Promise<void> {
    if (!this.header) return;
    const pixels = await this.decoder.decodeFrame(index);
    this.renderer.uploadFrame(pixels, this.header.width, this.header.height);
    getEl<HTMLInputElement>("scrubber").value = String(index);
    getEl<HTMLSpanElement>("info").textContent = `Frame ${index + 1} / ${this.decoder.frameCount}`;

    const audio = this.decoder.lastAudio;
    if (audio && audio.length > 0) {
      const gopStart = this.decoder.lastAudioStartFrame;
      const offset = this.gopAudioOffset(index, gopStart);
      this.audio.play(audio, offset);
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

function escapeHtml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}
