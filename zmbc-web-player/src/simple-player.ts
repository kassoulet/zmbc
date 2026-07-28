import "./simple-player.css";
/**
 * zmbv.tv web player — state machine tying the decoder, renderer, and UI.
 */

import { Decoder, HeaderInfo } from "zmbc-web-player-shared/decoder";
import { Renderer } from "zmbc-web-player-shared/renderer";
import { CRTPreset } from "zmbc-web-player-shared/shaders";
import { AudioPlayer } from "zmbc-web-player-shared/audio";
import { gopAudioOffset } from "zmbc-web-player-shared/audio-sync";
import JSZip from "jszip";
import { canvasToBlob, isAvifSupported } from "zmbc-web-player-shared/image-format";

/** How many decode-time samples to keep for the rolling FPS estimate. */
const TIMING_WINDOW = 120;

// ── Playlist types ──────────────────────────────────────────────────────

interface PlaylistTrack {
  name: string;
  source: File | string; // File for local, string for URL
  type: "file" | "url";
}

// ── Player ──────────────────────────────────────────────────────────────

export class Player {
  private decoder: Decoder;
  private renderer: Renderer;
  private header: HeaderInfo | null = null;

  private playing = false;
  private currentFrame = 0;
  private lastFrameTime = 0;
  private animId = 0;

  /** Prevents overlapping showFrame calls during seeks (streaming mode). */
  private pendingShowFrame: Promise<void> = Promise.resolve();

  // ── Audio ──────────────────────────────────────────────────────────

  private audio = new AudioPlayer();

  // ── Playlist state ──────────────────────────────────────────────────

  private playlist: PlaylistTrack[] = [];
  private currentTrackIdx = -1;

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
  private selCrt: HTMLSelectElement;
  private playlistEl: HTMLElement;
  private btnClearPlaylist: HTMLButtonElement;
  private btnExportPng: HTMLButtonElement;

  /** Bound keydown handler so we can remove it on destroy. */
  private boundKeydown: (e: KeyboardEvent) => void;

  // ── Decode-performance tracking (live stats in details overlay) ───

  /** Rolling window of frame decode latencies (ms). */
  private _decodeTimes: number[] = [];

  /** Whether the details overlay is visible. */
  private _detailsVisible = false;

  constructor() {
    const decodeWorker = new Worker(
      new URL("./decode-worker.ts", import.meta.url),
      { type: "module" },
    );
    this.decoder = new Decoder(decodeWorker);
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
    this.selCrt = document.getElementById("sel-crt") as HTMLSelectElement;
    this.playlistEl = document.getElementById("playlist-items") as HTMLElement;
    this.btnClearPlaylist = document.getElementById("btn-clear-playlist") as HTMLButtonElement;
    this.btnExportPng = document.getElementById("btn-export-png") as HTMLButtonElement;
    this.boundKeydown = this.makeKeydownHandler();

    this.bindEvents();
    window.addEventListener("resize", () => this.renderer.resize());
    this.bindDragDrop();
    this.renderPlaylist();
  }

  // ── events ────────────────────────────────────────────────────────────

  private bindEvents(): void {
    this.btnPlay.addEventListener("click", () => this.togglePlay());
    this.btnPrev.addEventListener("click", () => {
      this.playing = false;
      this.updatePlayButton();
      if (this.playlist.length > 1) {
        this.prevTrack();
      } else {
        this.seekTo(Math.max(0, this.currentFrame - 1));
      }
    });
    this.btnNext.addEventListener("click", () => {
      this.playing = false;
      this.updatePlayButton();
      if (this.playlist.length > 1) {
        this.nextTrack();
      } else {
        const max = this.decoder.frameCount;
        this.seekTo(Math.min(max > 0 ? max - 1 : 0, this.currentFrame + 1));
      }
    });

    this.scrubber.addEventListener("input", () => {
      const idx = parseInt(this.scrubber.value, 10);
      this.seekTo(idx);
    });

    this.fileInput.addEventListener("change", () => {
      const files = this.fileInput.files;
      if (files) {
        for (let i = 0; i < files.length; i++) {
          this.addToPlaylist(files[i]);
        }
      }
      this.fileInput.value = ""; // allow re-selecting the same file
    });

    this.btnLoadUrl.addEventListener("click", () => {
      const url = this.urlInput.value.trim();
      if (url) {
        this.addUrlToPlaylist(url);
        this.urlInput.value = "";
      }
    });

    // Enter key in URL input
    this.urlInput.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        const url = this.urlInput.value.trim();
        if (url) {
          this.addUrlToPlaylist(url);
          this.urlInput.value = "";
        }
      }
    });

    this.btnClearPlaylist.addEventListener("click", () => {
      this.clearPlaylist();
    });

    this.btnExportPng.addEventListener("click", () => {
      this.exportPngSequence();
    });

    this.selCrt.addEventListener("change", () => {
      this.renderer.crtPreset = this.selCrt.value as CRTPreset;
      this.showFrame(this.currentFrame);
    });

    // Keyboard shortcuts
    document.addEventListener("keydown", this.boundKeydown);
  }

  // ── drag-and-drop ──────────────────────────────────────────────────

  private dragDepth = 0;

  private bindDragDrop(): void {
    document.addEventListener("dragenter", (e) => {
      e.preventDefault();
      this.dragDepth++;
      document.body.classList.add("drag-over");
    });
    document.addEventListener("dragover", (e) => {
      e.preventDefault();
    });
    document.addEventListener("dragleave", (e) => {
      this.dragDepth--;
      if (this.dragDepth <= 0) {
        this.dragDepth = 0;
        document.body.classList.remove("drag-over");
      }
    });
    document.addEventListener("drop", (e) => {
      e.preventDefault();
      this.dragDepth = 0;
      document.body.classList.remove("drag-over");

      const files = e.dataTransfer?.files;
      if (files && files.length > 0) {
        let added = 0;
        for (let i = 0; i < files.length; i++) {
          if (files[i].name.toLowerCase().endsWith(".zmbc")) {
            this.addToPlaylist(files[i]);
            added++;
          }
        }
        if (added === 0) {
          this.setStatus("Only .zmbc files are supported");
        }
      }
    });
  }

  // ── loading ───────────────────────────────────────────────────────────

  private async loadFromFile(file: File): Promise<void> {
    this.setStatus(`Loading ${file.name}...`);
    this.playing = false;
    this.updatePlayButton();

    try {
      await this.decoder.initWasm();
      const buf = await file.arrayBuffer();
      this.header = await this.decoder.loadFromArrayBuffer(buf);
      await this.onLoaded();
    } catch (e: any) {
      this.setStatus(`Error: ${e.message}`);
    }
  }

  private async loadFromURL(url: string): Promise<void> {
    this.setStatus("Loading...");
    this.playing = false;
    this.updatePlayButton();

    try {
      await this.decoder.initWasm();
      this.header = await this.decoder.loadStreaming(url);
      await this.onLoaded();
      this.setStatus(
        this.decoder.streaming ? "Streaming (range-request)" : "Loaded"
      );
    } catch (e: any) {
      this.setStatus(`Error: ${e.message}`);
    }
  }

  private async onLoaded(): Promise<void> {
    if (!this.header) return;

    this.currentFrame = 0;
    const fc = this.decoder.frameCount;
    this.scrubber.max = String(fc > 0 ? fc - 1 : 0);
    this.scrubber.value = "0";
    this.resInfo.textContent = `${this.header.width}×${this.header.height} | ${this.header.framerate_num}/${this.header.framerate_den} Hz (${(this.header.framerate_num / this.header.framerate_den).toFixed(4)} Hz) | ${fc} fr`;
    this.setStatus("Loaded");
    await this.showFrame(0);
    this.renderer.resize();
  }

  // ── playlist ──────────────────────────────────────────────────────────

  /** Add a file to the playlist. If it's the first track, start playing. */
  private addToPlaylist(file: File): void {
    // Deduplicate by name.
    if (this.playlist.some((t) => t.type === "file" && (t.source as File).name === file.name)) return;
    this.playlist.push({ name: file.name, source: file, type: "file" });
    this.renderPlaylist();
    // If this is the first track, play it immediately.
    if (this.playlist.length === 1) {
      this.playTrack(0);
    } else {
      this.setStatus(`Added "${file.name}" to playlist (${this.playlist.length} tracks)`);
    }
  }

  /** Add a URL to the playlist. */
  private addUrlToPlaylist(url: string): void {
    // Deduplicate by URL.
    if (this.playlist.some((t) => t.type === "url" && t.source === url)) return;
    // Derive name from URL path.
    let name = url.split("/").pop() || url;
    // Remove query params.
    const q = name.indexOf("?");
    if (q !== -1) name = name.slice(0, q);
    if (!name) name = url;

    this.playlist.push({ name, source: url, type: "url" });
    this.renderPlaylist();
    if (this.playlist.length === 1) {
      this.playTrack(0);
    } else {
      this.setStatus(`Added "${name}" to playlist (${this.playlist.length} tracks)`);
    }
  }

  /** Play a specific track by index. */
  private async playTrack(index: number): Promise<void> {
    if (index < 0 || index >= this.playlist.length) return;

    this.currentTrackIdx = index;
    const track = this.playlist[index];
    this.renderPlaylist();

    if (track.type === "file") {
      await this.loadFromFile(track.source as File);
    } else {
      await this.loadFromURL(track.source as string);
    }
  }

  /** Remove a track from the playlist by index. */
  private removeTrack(index: number, e: MouseEvent): void {
    e.stopPropagation();
    if (index < 0 || index >= this.playlist.length) return;

    const removed = this.playlist.splice(index, 1)[0];

    if (index === this.currentTrackIdx) {
      // Currently playing track removed.
      if (this.playlist.length === 0) {
        this.currentTrackIdx = -1;
        this.setStatus("Playlist empty");
      } else {
        // Play the next track (or last if we removed the final one).
        const nextIdx = index < this.playlist.length ? index : index - 1;
      this.currentTrackIdx = nextIdx;
      this.playTrack(nextIdx).catch((e) => {
        this.setStatus(`Error loading track: ${e.message}`);
      });
    }
  } else if (index < this.currentTrackIdx) {
      this.currentTrackIdx--;
    }

    this.renderPlaylist();
    this.setStatus(`Removed "${removed.name}"`);
  }

  /** Clear the entire playlist. */
  private clearPlaylist(): void {
    this.playlist = [];
    this.currentTrackIdx = -1;
    this.renderPlaylist();
    this.setStatus("Playlist cleared");
  }

  /** Re-render the playlist UI. */
  private renderPlaylist(): void {
    this.playlistEl.innerHTML = "";

    if (this.playlist.length === 0) {
      const empty = document.createElement("div");
      empty.className = "playlist-empty";
      empty.textContent = "Drop .zmbc files or add URLs to build a playlist";
      this.playlistEl.appendChild(empty);
      return;
    }

    for (let i = 0; i < this.playlist.length; i++) {
      const t = this.playlist[i];
      const item = document.createElement("div");
      item.className = "playlist-item";
      if (i === this.currentTrackIdx) item.classList.add("active");

      const icon = document.createElement("span");
      icon.textContent = t.type === "url" ? "🔗" : "📁";
      icon.style.cssText = "font-size:11px;flex-shrink:0;";

      const name = document.createElement("span");
      name.className = "track-name";
      name.textContent = t.name;
      name.title = t.name;

      const remove = document.createElement("span");
      remove.className = "track-remove";
      remove.textContent = "✕";
      remove.addEventListener("click", (e) => this.removeTrack(i, e));

      item.appendChild(icon);
      item.appendChild(name);
      item.appendChild(remove);

      // Click to play this track.
      item.addEventListener("click", () => {
        if (i !== this.currentTrackIdx) {
          this.playing = false;
          this.updatePlayButton();
          this.playTrack(i).catch((e) => {
            this.setStatus(`Error loading track: ${e.message}`);
          });
        }
      });

      this.playlistEl.appendChild(item);
    }
  }

  /** Advance to the next track in the playlist. */
  private async nextTrack(): Promise<void> {
    if (this.playlist.length === 0) return;
    const nextIdx = this.currentTrackIdx + 1;
    if (nextIdx < this.playlist.length) {
      await this.playTrack(nextIdx);
    } else {
      await this.playTrack(0);
    }
  }

  /** Advance to the previous track. */
  private prevTrack(): void {
    if (this.playlist.length === 0) return;
    const prevIdx = this.currentTrackIdx - 1;
    if (prevIdx >= 0) {
      this.playTrack(prevIdx);
    } else {
      this.playTrack(this.playlist.length - 1);
    }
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

  private async playLoop(): Promise<void> {
    if (!this.playing || !this.header) return;

    const fNum = this.header.framerate_num;
    const fDen = this.header.framerate_den;
    const intervalMs = (1000 * fDen) / fNum;
    const now = performance.now();
    const elapsed = now - this.lastFrameTime;

    if (elapsed >= intervalMs) {
      const max = this.decoder.frameCount;
      const next = this.currentFrame + 1;
      if (next >= max) {
        // End of file reached.
        if (this.playlist.length > 1) {
          // Auto-advance to next track (loadFromFile/loadFromURL set playing=false).
          await this.nextTrack();
          this.playing = true;
          this.updatePlayButton();
          this.lastFrameTime = performance.now();
          this.animId = requestAnimationFrame(() => this.playLoop());
          return;
        }
        // No playlist: loop to start.
        this.currentFrame = 0;
      } else {
        this.currentFrame = next;
      }
      this.lastFrameTime = now - (elapsed % intervalMs);
      this.pendingShowFrame = this.pendingShowFrame.then(() =>
        this.showFrame(this.currentFrame).catch((e) => {
          this.setStatus(`Decode error: ${e.message}`);
        })
      );
    }

    this.animId = requestAnimationFrame(() => this.playLoop());
  }

  private seekTo(frame: number): void {
    const max = this.decoder.frameCount;
    frame = Math.max(0, Math.min(max > 0 ? max - 1 : 0, frame));
    if (frame === this.currentFrame) return;
    this.currentFrame = frame;
    this.pendingShowFrame = this.pendingShowFrame.then(() =>
      this.showFrame(frame).catch((e) => {
        this.setStatus(`Decode error: ${e.message}`);
      })
    );
  }

  private async showFrame(index: number): Promise<void> {
    if (!this.header) return;

    try {
      // ROADMAP use `decodeFrameAt()` to receive the per-GOP dims
      // alongside the pixel buffer, so the WebGL texture + canvas can
      // resize when the underlying container's GOPs carry different
      // dimensions (multi-res files per ROADMAP §6.34). `decodeFrame`
      // (Promise<Uint8Array>) remains in the API but only returns the
      // pixel buffer — single-res callers can keep using it.
      const t0 = performance.now();
      const dec = await this.decoder.decodeFrameAt(index);
      const decodeMs = performance.now() - t0;
      this.renderer.uploadFrame(dec.pixels, dec.width, dec.height);
      this.scrubber.value = String(index);
      this.frameInfo.textContent = `Frame ${index + 1} / ${this.decoder.frameCount}`;

      // Track decode timing for live stats in details overlay.
      this._decodeTimes.push(decodeMs);
      if (this._decodeTimes.length > TIMING_WINDOW) {
        this._decodeTimes.shift();
      }

      // Keep the details overlay live during playback.
      if (this._detailsVisible) {
        this.updateDetailsOverlay();
      }

      // Play audio from the most recent GOP block at the
      // correct per-frame offset for A/V sync.
      const audio = this.decoder.lastAudio;
      if (audio && audio.length > 0) {
        const gopStart = this.decoder.lastAudioStartFrame;
        const offset = gopAudioOffset(index, gopStart, this.header!);
        this.audio.play(audio, offset);
      }
    } catch (e: any) {
      this.setStatus(`Decode error: ${e.message}`);
    }
  }

  // ── Details overlay (merged video info + performance + cache) ────

  /** Toggle the details overlay. */
  private toggleDetails(): void {
    this._detailsVisible = !this._detailsVisible;
    const el = document.getElementById("details-overlay");
    if (el) {
      el.style.display = this._detailsVisible ? "block" : "none";
    }
    if (this._detailsVisible) {
      this.updateDetailsOverlay();
    }
  }

  /** Rebuild the details overlay content. */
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
          <span class="details-value">Web Worker</span>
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

  // ── PNG export ──────────────────────────────────────────────────────

  /** Export all frames as a ZIP of images (AVIF with PNG fallback). */
  private async exportPngSequence(): Promise<void> {
    if (!this.header || this.decoder.frameCount === 0) {
      this.setStatus("No frames to export");
      return;
    }

    const fc = this.decoder.frameCount;
    const w = this.header.width;
    const h = this.header.height;
    const btn = this.btnExportPng;
    btn.disabled = true;
    btn.textContent = "Exporting...";

    try {
      // Create offscreen canvas for rendering frames.
      const canvas = document.createElement("canvas");
      canvas.width = w;
      canvas.height = h;
      const ctx = canvas.getContext("2d")!;

      const zip = new JSZip();
      // Pad frame number to match frame count width.
      const digits = String(fc).length;

      for (let i = 0; i < fc; i++) {
        // Decode frame to RGBA pixels.
        const pixels = await this.decoder.decodeFrame(i);

        // Create ImageData — copy from WASM buffer to avoid detachment risk.
        const imgData = new ImageData(new Uint8ClampedArray(pixels), w, h);
        ctx.putImageData(imgData, 0, 0);

        // Convert canvas to AVIF blob (with PNG fallback).
        const blob = await canvasToBlob(canvas);
        if (!blob) throw new Error("Failed to create image blob");

        // Use .avif extension when AVIF is supported, else .png.
        const ext = isAvifSupported() ? "avif" : "png";
        const frameName = `frame_${String(i).padStart(digits, "0")}.${ext}`;
        zip.file(frameName, blob);

        // Update progress every 10 frames.
        if (i % 10 === 0 || i === fc - 1) {
          btn.textContent = `Exporting ${i + 1}/${fc}…`;
          this.setStatus(`Exporting frame ${i + 1} / ${fc}`);
          // Yield to keep the UI responsive.
          await new Promise((r) => setTimeout(r, 0));
        }
      }

      // Generate ZIP and trigger download.
      this.setStatus("Generating ZIP...");
      btn.textContent = "Generating ZIP...";
      const zipBlob = await zip.generateAsync({ type: "blob", compression: "DEFLATE" });

      const url = URL.createObjectURL(zipBlob);
      const a = document.createElement("a");
      a.href = url;
      a.download = "zmbv_frames.zip";
      document.body.appendChild(a);
      a.click();
      document.body.removeChild(a);
      URL.revokeObjectURL(url);

      const fmt = isAvifSupported() ? "AVIF" : "PNG";
      this.setStatus(`Exported ${fc} frames as ${fmt}s`);
    } catch (e: any) {
      this.setStatus(`Export error: ${e.message}`);
    } finally {
      btn.disabled = false;
      btn.textContent = "📦 Export PNGs";
    }
  }

  private setStatus(msg: string): void {
    this.statusText.textContent = msg;
  }

  /**
   * Create a bound keydown handler for keyboard shortcuts.
   * Stored separately so it can be removed in destroy().
   */
  private makeKeydownHandler(): (e: KeyboardEvent) => void {
    return (e: KeyboardEvent) => {
      const max = this.decoder.frameCount;
      switch (e.key) {
        case " ": e.preventDefault(); this.togglePlay(); break;
        case "ArrowRight": this.playing = false; this.updatePlayButton(); this.seekTo(Math.min(max > 0 ? max - 1 : 0, this.currentFrame + 1)); break;
        case "ArrowLeft": this.playing = false; this.updatePlayButton(); this.seekTo(Math.max(0, this.currentFrame - 1)); break;
        case "F1": e.preventDefault(); this.toggleDetails(); break;
      }
    };
  }

  /**
   * Clean up animation frames, audio, and event listeners before the player
   * is removed from the DOM by a route change. Called from main.ts.
   */
  destroy(): void {
    this.playing = false;
    cancelAnimationFrame(this.animId);
    this.audio.close();
    this._decodeTimes = [];
    document.removeEventListener("keydown", this.boundKeydown);
  }
}
