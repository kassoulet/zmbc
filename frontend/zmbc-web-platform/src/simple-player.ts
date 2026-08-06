import "./simple-player.css";
/**
 * ZMBC web player — state machine tying the decoder, renderer, and UI.
 */

import { setupDropZone } from "zmbc-web-player-shared/dom-helpers";
import { Decoder, HeaderInfo } from "zmbc-web-player-shared/decoder";
import { Renderer } from "zmbc-web-player-shared/renderer";
import { CRTPreset, ScalingMode } from "zmbc-web-player-shared/shaders";
import { getPlayerScaling, savePlayerScaling } from "zmbc-web-player-shared/user-preferences";
import { AudioPlayer, installAudioTraceHook } from "zmbc-web-player-shared/audio";
import { gopAudioOffset, resyncFrame } from "zmbc-web-player-shared/audio-sync";
import { buildDetailsOverlayHTML } from "zmbc-web-player-shared/details-overlay";
import JSZip from "jszip";
import { canvasToBlob, isAvifSupported } from "zmbc-web-player-shared/image-format";
import { isCrtEnabled } from "./features";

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

  /** Bound resize handler so `destroy()` can detach it. */
  private readonly _onResize = (): void => this.renderer.resize();
  /** Losing window focus must not be an implicit pause command. If the
   * browser suspends Web Audio in the background, resume it when focus or
   * visibility returns while the user still intends to play. */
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

  /** Cleanup for the document.body drop zone (detached in destroy()). */
  private _dragDropCleanup: (() => void) | null = null;
  /** Removes the `__zmbcAudioTrace()` console hook on destroy. */
  private _audioTraceCleanup: (() => void) | null = null;

  private playing = false;
  private currentFrame = 0;
  private lastFrameTime = 0;
  private animId = 0;

  /** Prevents overlapping showFrame calls during seeks (streaming mode). */
  private pendingShowFrame: Promise<void> = Promise.resolve();

  /** While true, the play loop is held back until the current GOP's audio
   *  is scheduled (startup audio gate — see `_currentGopAudioAvailable`).
   *  Without this, a slow first-GOP decode lets the video run ahead of the
   *  sound and the timeline anchor silently skips the beginning of the file. */
  private _waitingForAudio = false;
  /** Timeout that force-releases the startup audio gate so a file with no
   *  (or undecodable) audio can never freeze playback. */
  private _audioGateTimer: number | null = null;

  /** How long to wait for the first GOP's audio before starting playback
   *  without it (a no-audio track or a failed decode must not stall video). */
  private static readonly AUDIO_START_GATE_MS = 4000;

  /** Hidden-tab audio keep-alive interval (ms). Browsers clamp background-
   *  tab timers to ~1/s regardless, which is plenty: one tick re-crosses a
   *  whole GOP block (seconds of audio) through the decoder. */
  private static readonly BG_AUDIO_KEEPALIVE_MS = 500;

  // ── Audio ──────────────────────────────────────────────────────────

  private audio = new AudioPlayer();
  /** Timer id of the hidden-tab audio keep-alive (null when not running).
   *  While the tab is hidden, rAF is suspended so the play loop cannot
   *  advance; this timer keeps the Web Audio queue fed instead. */
  private _bgAudioTimer: number | null = null;
  /** PCM GOPs decoded while paused, drained when playback starts. */
  private _audioGeneration = -1;
  private _pendingPcmAudio = new Map<number, {
    bytes: Uint8Array;
    startFrame: number;
    sampleRate: number;
    channels: number;
  }>();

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
  private selCrt: HTMLSelectElement | null;
  private selScale: HTMLSelectElement | null;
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
    canvas.tabIndex = 0;
    canvas.setAttribute("role", "button");
    canvas.setAttribute("aria-label", "Play video");
    canvas.addEventListener("click", () => this.togglePlay());
    canvas.addEventListener("keydown", (event) => {
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        event.stopPropagation();
        this.togglePlay();
      }
    });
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
    this.selCrt = isCrtEnabled()
      ? (document.getElementById("sel-crt") as HTMLSelectElement | null)
      : null;
    this.selScale = document.getElementById("sel-scale") as HTMLSelectElement | null;
    // Restore the persisted scaling mode (the canvas re-fits on resize).
    this.renderer.scalingMode = getPlayerScaling() as ScalingMode;
    if (this.selScale) this.selScale.value = this.renderer.scalingMode;
    this.playlistEl = document.getElementById("playlist-items") as HTMLElement;
    this.btnClearPlaylist = document.getElementById("btn-clear-playlist") as HTMLButtonElement;
    this.btnExportPng = document.getElementById("btn-export-png") as HTMLButtonElement;
    this.boundKeydown = this.makeKeydownHandler();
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

    // Volume slider
    const volSlider = document.getElementById("s-volume") as HTMLInputElement;
    const volLabel = document.getElementById("s-volume-label") as HTMLElement;
    volSlider.addEventListener("input", () => {
      const v = parseFloat(volSlider.value);
      this.audio.volume = v;
      volLabel.textContent = v < 0.01 ? "🔇" : v < 0.4 ? "🔉" : "🔊";
    });

    this.bindEvents();
    this._audioTraceCleanup = installAudioTraceHook(this.audio);
    window.addEventListener("resize", this._onResize);
    window.addEventListener("focus", this._onWindowFocus);
    window.addEventListener("blur", this._onWindowBlur);
    document.addEventListener("visibilitychange", this._onVisibilityChange);
    this.bindDragDrop();
    this.renderPlaylist();
  }

  // ── events ────────────────────────────────────────────────────────────

  private bindEvents(): void {
    this.btnPlay.addEventListener("click", () => this.togglePlay());
    this.btnPrev.addEventListener("click", () => {
      this.pause();
      if (this.playlist.length > 1) {
        this.prevTrack();
      } else {
        this.seekTo(Math.max(0, this.currentFrame - 1));
      }
    });
    this.btnNext.addEventListener("click", () => {
      this.pause();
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

    if (this.selCrt) {
      this.selCrt.addEventListener("change", () => {
        this.renderer.crtPreset = this.selCrt!.value as CRTPreset;
        this.showFrame(this.currentFrame);
      });
    }

    // Scaling mode selector — re-fits the canvas and redraws the current
    // frame with the new shader, then persists the choice.
    if (this.selScale) {
      this.selScale.addEventListener("change", () => {
        const mode = this.selScale!.value as ScalingMode;
        if (mode === this.renderer.scalingMode) return;
        this.renderer.scalingMode = mode;
        savePlayerScaling(mode);
        this.renderer.resize();
        this.showFrame(this.currentFrame);
      });
    }

    // Keyboard shortcuts
    document.addEventListener("keydown", this.boundKeydown);
  }

  // ── drag-and-drop ──────────────────────────────────────────────────

  private bindDragDrop(): void {
    // document.body persists across route changes, so keep the cleanup
    // returned by setupDropZone and detach the listeners in destroy().
    this._dragDropCleanup = setupDropZone(document.body, {
      activeClass: "drag-over",
      onDrop: (files) => {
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
      },
    });
  }

  // ── loading ───────────────────────────────────────────────────────────

  private async loadFromFile(file: File): Promise<void> {
    this.setStatus(`Loading ${file.name}...`);
    this.pause();
    this.audio.resetTimeline();
    this._pendingPcmAudio.clear();

    try {
      await this.decoder.initWasm();
      const buf = await file.arrayBuffer();
      this.header = await this.decoder.loadFromArrayBuffer(buf);
      this._audioGeneration = this.decoder.audioGeneration;
      await this.onLoaded();
    } catch (e: any) {
      this.setStatus(`Error: ${e.message}`);
    }
  }

  private async loadFromURL(url: string): Promise<void> {
    this.setStatus("Loading...");
    this.pause();
    this.audio.resetTimeline();
    this._pendingPcmAudio.clear();

    try {
      await this.decoder.initWasm();
      this.header = await this.decoder.loadStreaming(url);
      this._audioGeneration = this.decoder.audioGeneration;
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

    // Pin viewport to the header's max dimensions so multi-res files
    // don't cause the canvas to resize between GOPs of different sizes.
    this.renderer.setViewport(this.header.width, this.header.height);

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
          this.pause();
          this.playTrack(i).catch((e) => {
            this.setStatus(`Error loading track: ${e.message}`);
          });
        }
      });

      this.playlistEl.appendChild(item);
    }
  }

  /** Load and play a capture from a URL (public entry point — used by the
   *   landing page's embedded player to auto-load the bundled demo). */
  loadUrl(url: string): void {
    this.addUrlToPlaylist(url);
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
      // Resume audio from wherever it was suspended (mid-GOP pause/resume
      // stays in sync with the frame). Schedule the active PCM GOP now;
      // future GOPs are scheduled by the decoder callback.
      this.audio.resume();
      this.scheduleCurrentPcmAudio();
      this.drainPendingPcmAudio();
      // The current GOP's audio may still be decoding (typical right after a
      // load or seek on large GOPs). If so, gate frame advancement until it
      // lands (playLoop idles, the audio-ready callback releases via
      // tryStartPlayLoop, and a timeout is the fallback for files whose
      // audio never arrives). Without the gate the video runs ahead of the
      // sound and the timeline anchor silently skips the beginning.
      if (!this._currentGopAudioAvailable()) {
        this._waitingForAudio = true;
        this._audioGateTimer = window.setTimeout(() => this.forceReleaseAudioGate(), Player.AUDIO_START_GATE_MS);
      }
      this.startPlayLoop();
    } else {
      // Suspend the AudioContext so a paused video doesn't keep playing out
      // up to a full GOP of audio. See OPUS-REVIEW finding 3.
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
    this.playLoop();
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
    this._bgAudioTimer = window.setInterval(
      () => this._backgroundAudioTick(),
      Player.BG_AUDIO_KEEPALIVE_MS,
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
    const pos = this.audio.mediaPosition;
    const max = this.decoder.frameCount;
    if (pos !== null && max > 0) {
      const fps = this.header.framerate_num / this.header.framerate_den;
      const target = Math.min(max - 1, Math.max(0, Math.floor(pos * fps)));
      if (target > this.currentFrame) {
        this.currentFrame = target;
        this.pendingShowFrame = this.pendingShowFrame.then(() =>
          this.showFrame(target, true).catch((e) => {
            this.setStatus(`Decode error: ${e.message}`);
          })
        );
      }
      // EOF reached while hidden: no more GOPs to decode or schedule — stop
      // the keep-alive (the play loop handles end-of-file when the tab
      // becomes visible again; nothing to keep feeding here).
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

  /** Stop playback and suspend audio. Centralises the `playing=false`
   *  transition so every pause path (transport buttons, keyboard arrows,
   *  scrubber, track switch, export) also stops the audio. */
  private pause(): void {
    this.playing = false;
    this.updatePlayButton();
    this._stopBackgroundAudio();
    this.audio.pause();
    this._waitingForAudio = false;
    if (this._audioGateTimer !== null) {
      clearTimeout(this._audioGateTimer);
      this._audioGateTimer = null;
    }
  }

  private updatePlayButton(): void {
    this.btnPlay.textContent = this.playing ? "⏸ Pause" : "▶ Play";
    const canvas = document.getElementById("canvas");
    canvas?.setAttribute("aria-label", this.playing ? "Pause video" : "Play video");
  }

  private async playLoop(): Promise<void> {
    if (!this.playing || !this.header) return;

    const fNum = this.header.framerate_num;
    const fDen = this.header.framerate_den;
    const intervalMs = (1000 * fDen) / fNum;
    const now = performance.now();
    const elapsed = now - this.lastFrameTime;

    // While the audio gate is up (startup, loop restart, or a seek made
    // while playing), hold the CURRENT frame: advancing the video ahead of
    // the sound would make the timeline anchor skip the beginning of the
    // new position. The chain stays alive; the audio-ready callback (or the
    // gate timeout) calls startPlayLoop() to resume advancing.
    if (this._waitingForAudio) {
      this.animId = requestAnimationFrame(() => this.playLoop());
      return;
    }

    if (elapsed >= intervalMs) {
      const max = this.decoder.frameCount;
      // Reconcile against the audio clock before advancing. Inert while A/V
      // agree within MAX_AV_DRIFT_FRAMES; past that the audio clock wins, so a
      // late GOP's epoch shift cannot become permanent drift. See resyncFrame.
      const next = resyncFrame({
        currentFrame: this.currentFrame,
        wallTarget: this.currentFrame + 1,
        audioPosition: this.audio.mediaPosition,
        framerateNum: fNum,
        framerateDen: fDen,
      });
      if (next >= max) {
        // End of file reached.
        if (this.playlist.length > 1) {
          // Auto-advance to next track (loadFromFile/loadFromURL set playing=false).
          await this.nextTrack();
          this.playing = true;
          this.updatePlayButton();
          // Gate frame advancement until the new track's first GOP audio is
          // scheduled (same startup anchor-skip problem across tracks).
          if (!this._currentGopAudioAvailable()) {
            this._waitingForAudio = true;
            this._audioGateTimer = window.setTimeout(() => this.forceReleaseAudioGate(), Player.AUDIO_START_GATE_MS);
          }
          this.lastFrameTime = performance.now();
          this.animId = requestAnimationFrame(() => this.playLoop());
          return;
        }
        // No playlist: loop to start. A loop restart is a hard seek back to
        // frame 0: re-anchor the audio timeline so the re-scheduled GOPs
        // land on a fresh epoch instead of colliding with the stale one
        // (which produced overlapping/doubled audio at every loop point).
        this.audio.resetTimeline();
        this._pendingPcmAudio.clear();
        this.currentFrame = 0;
        // The re-decode of GOP 0 takes a moment on large files — hold frame
        // advancement until its audio is scheduled so the restart is seamless.
        if (!this._currentGopAudioAvailable()) {
          this._waitingForAudio = true;
          this._audioGateTimer = window.setTimeout(() => this.forceReleaseAudioGate(), Player.AUDIO_START_GATE_MS);
        }
      } else {
        this.currentFrame = next;
      }
      this.lastFrameTime = now - (elapsed % intervalMs);
      this.pendingShowFrame = this.pendingShowFrame.then(() =>
        this.showFrame(this.currentFrame, true).catch((e) => {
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
    this.audio.resetTimeline();
    this._pendingPcmAudio.clear();
    this.currentFrame = frame;
    // A seek made while playing must not let the video run ahead of the
    // seek target's audio (same anchor-skip problem as startup).
    if (this.playing && !this._currentGopAudioAvailable()) {
      this._waitingForAudio = true;
      this._audioGateTimer = window.setTimeout(() => this.forceReleaseAudioGate(), Player.AUDIO_START_GATE_MS);
    }
    this.pendingShowFrame = this.pendingShowFrame.then(() =>
      this.showFrame(frame).catch((e) => {
        this.setStatus(`Decode error: ${e.message}`);
      })
    );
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

  /** @param sequential True only when the playback loop is advancing to the
   *   next frame. Lets `AudioPlayer` keep the running source instead of
   *   inferring "sequential vs seek" from wall-clock spacing, which
   *   misfires once frames take longer than 50 ms (CPU throttling). */
  private async showFrame(index: number, sequential = false): Promise<void> {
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

      // Only start audio while playing. Scrubbing / frame-stepping while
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
      decoderLabel: "Web Worker",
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
      audioTimeline: this.audio.timelineDiagnostics,
      gopCacheSize: this.decoder.gopCacheSize,
      gopCacheBytes: this.decoder.gopCacheBytes,
      prefetchQueueLen: this.decoder.prefetchQueueLength,
      decodedQueueBytes: this.decoder.decodedQueueBytes,
      bgDecodesLaunched: this.decoder.backgroundDecodesLaunched,
      bgDecodesSkipped: this.decoder.backgroundDecodesSkipped,
      totalDecodedBlocks: this.decoder.totalDecodedBlocks,
      bandwidthEstimate: 0,
    });
  }

  // ── PNG export ──────────────────────────────────────────────────────

  /** Export all frames as a ZIP of images (AVIF with PNG fallback). */
  private async exportPngSequence(): Promise<void> {
    if (!this.header || this.decoder.frameCount === 0) {
      this.setStatus("No frames to export");
      return;
    }

    // Pause playback first: export decodes EVERY frame on the same streaming
    // Decoder the play loop uses, and that state machine is NOT re-entrant.
    // Decoding while `playLoop()` is mid-`showFrame` corrupts it (same bug
    // class as the watch.ts thumbnail-grid race, 2026-08-01). Export gets
    // exclusive decoder access.
    this.pause();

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
        // Decode frame to RGBA pixels, serialized through the same
        // `pendingShowFrame` chain the play loop and seeks use. Even with
        // playback paused, a user scrubbing mid-export would otherwise issue
        // an overlapping decode on the non-re-entrant streaming decoder.
        // `decodeP` is the typed Promise<Uint8Array>; `pendingShowFrame` stays
        // Promise<void> and is neutralized against rejection so a failed
        // export can't poison the playback chain with a rejected promise.
        const decodeP = this.pendingShowFrame.then(() => this.decoder.decodeFrame(i));
        this.pendingShowFrame = decodeP.then(() => undefined, () => undefined);
        const pixels = await decodeP;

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
        case "ArrowRight": this.pause(); this.seekTo(Math.min(max > 0 ? max - 1 : 0, this.currentFrame + 1)); break;
        case "ArrowLeft": this.pause(); this.seekTo(Math.max(0, this.currentFrame - 1)); break;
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
    document.removeEventListener("keydown", this.boundKeydown);
    window.removeEventListener("resize", this._onResize);
    window.removeEventListener("focus", this._onWindowFocus);
    window.removeEventListener("blur", this._onWindowBlur);
    document.removeEventListener("visibilitychange", this._onVisibilityChange);
    if (this._audioTraceCleanup) {
      this._audioTraceCleanup();
      this._audioTraceCleanup = null;
    }
    this.audio.close();
    // Release the WebGL context — browsers cap live contexts and force-lose
    // the oldest past the limit, so every /player visit that skips this
    // leaks a context and its GPU memory. See OPUS-REVIEW finding 2.
    this.renderer.dispose();
    this._decodeTimes = [];
    if (this._dragDropCleanup) {
      this._dragDropCleanup();
      this._dragDropCleanup = null;
    }
    // Free the WASM decoder (and its decode worker) — wasm-bindgen objects
    // aren't GC'd by JS, so without this every /player visit leaks the
    // decoder's full-file buffer clone and decode state.
    this.decoder.free();
  }
}
