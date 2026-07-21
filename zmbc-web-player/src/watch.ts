/**
 * Watch view — single-capture player with basic transport controls.
 */

import { Decoder, HeaderInfo } from "zmbc-web-player-shared/decoder";
import { Renderer } from "zmbc-web-player-shared/renderer";
import { CRTPreset } from "zmbc-web-player-shared/shaders";
import { AudioPlayer } from "zmbc-web-player-shared/audio";
import { gopAudioOffset } from "zmbc-web-player-shared/audio-sync";
import { PlayerStats } from "zmbc-web-player-shared/player-stats";
import { escapeHtml } from "zmbc-web-player-shared/dom";
import { navigate } from "./router";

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
        <button id="play" class="control-btn" title="Play/Pause (Space)" aria-label="Play video">▶ Play</button>
        <button id="prev" class="control-btn" title="Previous frame (Left Arrow)" aria-label="Previous frame">◀</button>
        <button id="next" class="control-btn" title="Next frame (Right Arrow)" aria-label="Next frame">▶</button>
        <input type="range" id="scrubber" min="0" max="0" value="0" class="scrubber">
        <span id="info" class="frame-info">Frame 0 / 0</span>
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
      </div>
      <div id="status" class="status">Loading…</div>
    </div>
  `;

  document.getElementById("back")!.addEventListener("click", () => navigate("/"));

  // Clean up any previous WatchApp instance before creating a new one.
  let prevApp = (container as any).__watchApp as WatchApp | undefined;
  if (prevApp) {
    prevApp.destroy();
  }

  const canvas = document.getElementById("canvas") as HTMLCanvasElement;
  const renderer = new Renderer(canvas);
  const decoder = new Decoder();
  const app = new WatchApp(decoder, renderer, url, container);
  (container as any).__watchApp = app;
  app.init().catch((e) => setStatus(`Error: ${e.message}`));
}

class WatchApp {
  private playing = false;
  private currentFrame = 0;
  private lastFrameTime = 0;
  private animId = 0;
  private header: HeaderInfo | null = null;
  private audio = new AudioPlayer();

  /** Public so renderWatch can access it for debug / stats cleanup. */
  stats: PlayerStats | null = null;
  private container: HTMLElement;

  constructor(
    private decoder: Decoder,
    private renderer: Renderer,
    private url: string,
    container: HTMLElement,
  ) {
    this.container = container;
  }

  async init(): Promise<void> {
    await this.decoder.initWasm();
    this.header = await this.decoder.loadStreaming(this.url);
    this.stats = new PlayerStats({ parent: this.container });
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

  /** Clean up the WatchApp — destroy stats overlay and cancel animation. */
  destroy(): void {
    this.playing = false;
    cancelAnimationFrame(this.animId);
    this.stats?.destroy();
    this.stats = null;
  }

  private async showFrame(index: number): Promise<void> {
    if (!this.header) return;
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
    this.stats?.recordDecode(decodeMs, index, this.decoder.frameCount, dec.width, dec.height);

    const audio = this.decoder.lastAudio;
    if (audio && audio.length > 0) {
      const gopStart = this.decoder.lastAudioStartFrame;
      const offset = gopAudioOffset(index, gopStart, this.header!);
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

