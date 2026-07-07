/**
 * zmbv.tv web player — state machine tying the decoder, renderer, and UI.
 */

import { Decoder, HeaderInfo } from "./decoder";
import { Renderer } from "./renderer";

export class Player {
  private decoder = new Decoder();
  private renderer: Renderer;
  private header: HeaderInfo | null = null;

  private playing = false;
  private currentFrame = 0;
  private lastFrameTime = 0;
  private animId = 0;

  // UI elements
  private btnPlay: HTMLButtonElement;
  private btnPrev: HTMLButtonElement;
  private btnNext: HTMLButtonElement;
  private scrubber: HTMLInputElement;
  private frameInfo: HTMLSpanElement;
  private resInfo: HTMLSpanElement;
  private statusText: HTMLSpanElement;
  private fileInput: HTMLInputElement;
  private urlInput: HTMLInputElement;
  private btnLoadUrl: HTMLButtonElement;
  private chkCrt: HTMLInputElement;

  constructor() {
    const canvas = document.getElementById("canvas") as HTMLCanvasElement;
    this.renderer = new Renderer(canvas);

    // Grab DOM refs
    this.btnPlay = document.getElementById("btn-play") as HTMLButtonElement;
    this.btnPrev = document.getElementById("btn-prev") as HTMLButtonElement;
    this.btnNext = document.getElementById("btn-next") as HTMLButtonElement;
    this.scrubber = document.getElementById("scrubber") as HTMLInputElement;
    this.frameInfo = document.getElementById("frame-info") as HTMLSpanElement;
    this.resInfo = document.getElementById("res-info") as HTMLSpanElement;
    this.statusText = document.getElementById("status-text") as HTMLSpanElement;
    this.fileInput = document.getElementById("file-input") as HTMLInputElement;
    this.urlInput = document.getElementById("url-input") as HTMLInputElement;
    this.btnLoadUrl = document.getElementById("btn-load-url") as HTMLButtonElement;
    this.chkCrt = document.getElementById("chk-crt") as HTMLInputElement;

    this.bindEvents();
    window.addEventListener("resize", () => this.renderer.resize());
  }

  // ── events ────────────────────────────────────────────────────────────

  private bindEvents(): void {
    this.btnPlay.addEventListener("click", () => this.togglePlay());
    this.btnPrev.addEventListener("click", () => {
      this.playing = false;
      this.updatePlayButton();
      this.seekTo(Math.max(0, this.currentFrame - 1));
    });
    this.btnNext.addEventListener("click", () => {
      this.playing = false;
      this.updatePlayButton();
      this.seekTo(Math.min((this.header?.frame_count ?? 1) - 1, this.currentFrame + 1));
    });

    this.scrubber.addEventListener("input", () => {
      const idx = parseInt(this.scrubber.value, 10);
      this.seekTo(idx);
    });

    this.fileInput.addEventListener("change", () => {
      const file = this.fileInput.files?.[0];
      if (file) this.loadFromFile(file);
    });

    this.btnLoadUrl.addEventListener("click", () => {
      const url = this.urlInput.value.trim();
      if (url) this.loadFromURL(url);
    });

    this.chkCrt.addEventListener("change", () => {
      this.renderer.crtEnabled = this.chkCrt.checked;
      this.showFrame(this.currentFrame);
    });

    // Keyboard shortcuts
    document.addEventListener("keydown", (e) => {
      switch (e.key) {
        case " ": e.preventDefault(); this.togglePlay(); break;
        case "ArrowRight": this.playing = false; this.updatePlayButton(); this.seekTo(this.currentFrame + 1); break;
        case "ArrowLeft": this.playing = false; this.updatePlayButton(); this.seekTo(Math.max(0, this.currentFrame - 1)); break;
      }
    });
  }

  // ── loading ───────────────────────────────────────────────────────────

  private async loadFromFile(file: File): Promise<void> {
    this.setStatus("Loading...");
    this.playing = false;
    this.updatePlayButton();

    try {
      await this.decoder.initWasm();
      const buf = await file.arrayBuffer();
      this.header = this.decoder.loadFromArrayBuffer(buf);
      this.onLoaded();
    } catch (e: any) {
      this.setStatus(`Error: ${e.message}`);
    }
  }

  private async loadFromURL(url: string): Promise<void> {
    this.setStatus("Loading...");
    this.playing = false;
    this.updatePlayButton();

    try {
      this.header = await this.decoder.load(url);
      this.onLoaded();
    } catch (e: any) {
      this.setStatus(`Error: ${e.message}`);
    }
  }

  private onLoaded(): void {
    if (!this.header) return;

    this.currentFrame = 0;
    this.scrubber.max = String(this.header.frame_count - 1);
    this.scrubber.value = "0";
    this.resInfo.textContent = `${this.header.width}×${this.header.height} | ${this.header.framerate_num}/${this.header.framerate_den} Hz (${(this.header.framerate_num / this.header.framerate_den).toFixed(4)} Hz) | ${this.header.frame_count} fr`;
    this.setStatus("Loaded");
    this.showFrame(0);
    this.renderer.resize();
  }

  // ── playback ──────────────────────────────────────────────────────────

  private togglePlay(): void {
    this.playing = !this.playing;
    this.updatePlayButton();
    if (this.playing) {
      this.lastFrameTime = performance.now();
      this.playLoop();
    }
  }

  private updatePlayButton(): void {
    this.btnPlay.textContent = this.playing ? "⏸ Pause" : "▶ Play";
  }

  private playLoop(): void {
    if (!this.playing || !this.header) return;

    // Exact rational frame interval: 1000ms * den / num.
    // The wasm ZmbzHeader::read rejects zero denominator at boundary,
    // so `framerate_den` must be > 0 here.
    const fNum = this.header.framerate_num;
    const fDen = this.header.framerate_den;
    const intervalMs = (1000 * fDen) / fNum;
    const now = performance.now();
    const elapsed = now - this.lastFrameTime;

    if (elapsed >= intervalMs) {
      const next = this.currentFrame + 1;
      if (next >= (this.header?.frame_count ?? 0)) {
        // Loop to start
        this.currentFrame = 0;
      } else {
        this.currentFrame = next;
      }
      this.lastFrameTime = now - (elapsed % intervalMs);
      this.showFrame(this.currentFrame);
    }

    this.animId = requestAnimationFrame(() => this.playLoop());
  }

  private seekTo(frame: number): void {
    frame = Math.max(0, Math.min((this.header?.frame_count ?? 1) - 1, frame));
    if (frame === this.currentFrame) return;
    this.currentFrame = frame;
    this.showFrame(frame);
  }

  private showFrame(index: number): void {
    if (!this.header) return;

    try {
      const pixels = this.decoder.decodeFrame(index);
      this.renderer.uploadFrame(pixels, this.header.width, this.header.height);
      this.scrubber.value = String(index);
      this.frameInfo.textContent = `Frame ${index + 1} / ${this.header.frame_count}`;
    } catch (e: any) {
      this.setStatus(`Decode error: ${e.message}`);
    }
  }

  private setStatus(msg: string): void {
    this.statusText.textContent = msg;
  }
}
