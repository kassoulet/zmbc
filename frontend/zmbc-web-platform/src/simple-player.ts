import "./simple-player.css";
/**
 * ZMBC web player — state machine tying the decoder, renderer, and UI.
 */

import { attachChromeIdle } from "./chrome-idle";
import { setupDropZone } from "zmbc-web-player-shared/dom-helpers";
import { Decoder, HeaderInfo } from "zmbc-web-player-shared/decoder";
import { Renderer } from "zmbc-web-player-shared/renderer";
import { DisplayControls } from "zmbc-web-player-shared/display-controls";
import { resolveFetchPolicy } from "zmbc-web-player-shared/fetch-policy";
import type { DecoderFetchPolicy } from "zmbc-web-player-shared/fetch-policy";
import { installAudioTraceHook } from "zmbc-web-player-shared/audio";
import { installFetchTraceHook } from "zmbc-web-player-shared/fetch-trace";
import { AudioTimeline, type AudioTimelineHost } from "zmbc-web-player-shared/audio-timeline";
import { DetailsOverlayController } from "zmbc-web-player-shared/details-overlay-controller";
import { PerfConsole, perfConsoleEnabled, type PerfSnapshot } from "zmbc-web-player-shared/perf-console";
import { pixelFormatLabel, audioLabel, compressionLabel } from "zmbc-web-player-shared/format-helpers";
import { installGopTraceHook, gopTraceStats } from "zmbc-web-player-shared/gop-trace";
import { gopAudioOffset, resyncFrame } from "zmbc-web-player-shared/audio-sync";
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

  /** Detaches the chrome idle-fade listeners (called from `destroy`). */
  private _chromeIdleDetach: (() => void) | null = null;
  /** Bound resize handler so `destroy()` can detach it. */
  private readonly _onResize = (): void => this.renderer.resize();
  /** Losing window focus must not be an implicit pause command. If the
   * browser suspends Web Audio in the background, resume it when focus or
   * visibility returns while the user still intends to play. */
  private readonly _onWindowFocus = (): void => {
    this.timeline.stopBackground();
    if (this.playing) this.audio.resume();
  };
  /** Window blur is a softer signal than tab hide, but on some platforms
   * it still throttles rAF — keep the audio pipeline fed either way. */
  private readonly _onWindowBlur = (): void => {
    if (this.playing) this.timeline.startBackground();
  };
  private readonly _onVisibilityChange = (): void => {
    if (document.visibilityState === "visible") {
      this.timeline.stopBackground();
      if (this.playing) this.audio.resume();
    } else if (this.playing) {
      // Hidden tabs suspend requestAnimationFrame, so the play loop — and
      // with it the decoder's decode-ahead chain feeding scheduleGop —
      // stops. Without a keep-alive the Web Audio queue drains and the
      // audio goes silent until the tab is shown again.
      this.timeline.startBackground();
    }
  };

  /** Cleanup for the document.body drop zone (detached in destroy()). */
  private _dragDropCleanup: (() => void) | null = null;
  /** Removes the `__zmbcAudioTrace()` console hook on destroy. */
  private _audioTraceCleanup: (() => void) | null = null;
  /** Removes the `__zmbcFetchTrace()` console hook on destroy. */
  private _fetchTraceCleanup: (() => void) | null = null;
  private _gopTraceCleanup: (() => void) | null = null;

  private playing = false;
  private currentFrame = 0;
  private lastFrameTime = 0;
  private animId = 0;

  /** Prevents overlapping showFrame calls during seeks (streaming mode). */
  private pendingShowFrame: Promise<void> = Promise.resolve();

  // ── Audio ──────────────────────────────────────────────────────────
  //
  // The Web Audio timeline, the pending-PCM queue, the startup gate and the
  // hidden-tab keep-alive all live in the shared `AudioTimeline` — they were
  // duplicated byte-for-byte with watch.ts. Frame
  // rendering and its serialisation stay here: this view chains onto
  // `pendingShowFrame`, watch.ts guards with `_decodingFrame`, and merging
  // those silently would be a re-entrancy bug neither player had.

  /** Assigned in the constructor, once `decoder` exists. */
  private timeline!: AudioTimeline;
  /** Shorthand for the timeline's AudioPlayer (volume, overlay, pause/resume). */
  private get audio() {
    return this.timeline.audio;
  }

  /** Live view of this player for `AudioTimeline`. Getters, not values, so the
   *  timeline always reads current state rather than a construction-time
   *  snapshot. */
  private _audioHost(): AudioTimelineHost {
    const view = this;
    return {
      get decoder() {
        return view.decoder;
      },
      get header() {
        return view.header;
      },
      get currentFrame() {
        return view.currentFrame;
      },
      get playing() {
        return view.playing;
      },
      resumePlayLoop: () => view.startPlayLoop(),
      // This view serialises frame rendering through `pendingShowFrame`.
      requestFrame: (frame: number) => {
        view.currentFrame = frame;
        view.pendingShowFrame = view.pendingShowFrame.then(() =>
          view.showFrame(frame, true).catch((e) => {
            view.setStatus(`Decode error: ${e.message}`);
          }),
        );
      },
    };
  }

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
  /** Scale / aspect / CRT controls (shared with the watch page). */
  private display: DisplayControls;
  private playlistEl: HTMLElement;
  private btnClearPlaylist: HTMLButtonElement;
  private btnExportPng: HTMLButtonElement;
  private btnFullscreen: HTMLButtonElement | null = null;

  /** Bound keydown handler so we can remove it on destroy. */
  private boundKeydown: (e: KeyboardEvent) => void;
  private readonly _onFullscreenChange = (): void => {
    const canvas = document.getElementById("canvas");
    if (canvas) {
      canvas.classList.toggle("fullscreen-active", !!document.fullscreenElement);
    }
  };

  // ── Decode-performance tracking (live stats in details overlay) ───

  /** Rolling window of frame decode latencies (ms). */
  private _decodeTimes: number[] = [];
  /** Rolling window of renderer cost (ms): texture upload + draw. See the
   *  matching field on the watch view for why it is tracked apart from
   *  decode. */
  private _renderTimes: number[] = [];
  /** Rolling window of presentation latency (ms): upload start to the
   *  compositor tick that put the frame on screen. */
  private _presentTimes: number[] = [];
  /** True while a presentation sample awaits its rAF callback. */
  private _presentPending = false;

  /** Whether the details overlay is visible. */
  /** F1 overlay — visibility + data plumbing live in the shared controller. */
  private overlay!: DetailsOverlayController;

  /** Console profile + rolling performance summary — see the watch view's
   *  copy for why this is independent of the F1 overlay. */
  private _perfConsole: PerfConsole;

  /** @param fetchPolicy Optional session streaming fetch policy (GOP depth /
   *   request floor / cap). Resolved from URL params + saved preference by
   *   the caller (main.ts passes `resolveFetchPolicy(query)`); defaults when
   *   omitted (e.g. tests). */
  constructor(fetchPolicy?: DecoderFetchPolicy) {
    const decodeWorker = new Worker(
      new URL("./decode-worker.ts", import.meta.url),
      { type: "module" },
    );
    this.decoder = new Decoder(decodeWorker, fetchPolicy);
    this.timeline = new AudioTimeline(this._audioHost());
    const player = this;
    const appRoot = document.getElementById("app");
    if (appRoot) this._chromeIdleDetach = attachChromeIdle(appRoot, () => player.playing);
    this._perfConsole = new PerfConsole(
      () => player._perfSnapshot(),
      perfConsoleEnabled(typeof location === "undefined" ? null : new URLSearchParams(location.search)),
    );
    this.overlay = new DetailsOverlayController({
      decoder: this.decoder,
      audio: this.timeline.audio,
      decodeTimes: this._decodeTimes,
      renderTimes: this._renderTimes,
      presentTimes: this._presentTimes,
      decoderLabel: "Web Worker",
      get currentFrame() {
        return player.currentFrame;
      },
    });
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
    // Persisted scale / aspect / CRT, keyboard S / A / C.
    this.display = new DisplayControls({
      renderer: this.renderer,
      scaleSelect: document.getElementById("sel-scale") as HTMLSelectElement | null,
      crtSelect: isCrtEnabled() ? (document.getElementById("sel-crt") as HTMLSelectElement | null) : null,
      aspectButton: document.getElementById("btn-aspect") as HTMLButtonElement | null,
      crtSettingsButton: document.getElementById("btn-crt-settings") as HTMLButtonElement | null,
      crtPanel: document.getElementById("s-crt-panel"),
      crtEnabled: isCrtEnabled(),
      redraw: () => {
        if (this.header) this.showFrame(this.currentFrame).catch(() => {});
      },
      notify: (msg) => this.setStatus(msg),
    });
    this.playlistEl = document.getElementById("playlist-items") as HTMLElement;
    this.btnClearPlaylist = document.getElementById("btn-clear-playlist") as HTMLButtonElement;
    this.btnExportPng = document.getElementById("btn-export-png") as HTMLButtonElement;
    this.btnFullscreen = document.getElementById("btn-fullscreen") as HTMLButtonElement | null;
    this.boundKeydown = this.makeKeydownHandler();
    this.decoder.setAudioReadyCallback(this.timeline.onAudioReady);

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
    this._fetchTraceCleanup = installFetchTraceHook();
    this._gopTraceCleanup = installGopTraceHook();
    window.addEventListener("resize", this._onResize);
    window.addEventListener("focus", this._onWindowFocus);
    window.addEventListener("blur", this._onWindowBlur);
    document.addEventListener("visibilitychange", this._onVisibilityChange);
    this.bindDragDrop();
    document.addEventListener("fullscreenchange", this._onFullscreenChange);
    this.renderPlaylist();
  }

  // ── events ────────────────────────────────────────────────────────────

  private bindEvents(): void {
    this.btnPlay.addEventListener("click", () => this.togglePlay());
    this.btnPrev.addEventListener("click", () => {
      // Single-track prev is a frame seek: keep playing (native behaviour).
      // Track switching pauses — loading a new file/URL stops playback anyway.
      if (this.playlist.length > 1) {
        this.pause();
        this.prevTrack();
      } else {
        this.seekTo(Math.max(0, this.currentFrame - 1));
      }
    });
    this.btnNext.addEventListener("click", () => {
      if (this.playlist.length > 1) {
        this.pause();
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

    if (this.btnFullscreen) {
      this.btnFullscreen.addEventListener("click", () => this.toggleFullscreen());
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
    this.timeline.reset();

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
    this.pause();
    this.timeline.reset();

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

    // Pin viewport to the header's max dimensions so multi-res files
    // don't cause the canvas to resize between GOPs of different sizes.
    this.renderer.setViewport(this.header.width, this.header.height);
    // Each GOP is shown at its own size and aspect (multi-resolution files).
    this.renderer.followFrameSize = true;
    this.display.setVideo(this.header.width, this.header.height, this.header.display_aspect_ratio);

    this.currentFrame = 0;
    const fc = this.decoder.frameCount;
    this.scrubber.max = String(fc > 0 ? fc - 1 : 0);
    this.scrubber.value = "0";
    const resSuffix = ` | ${this.header.framerate_num}/${this.header.framerate_den} Hz (${(this.header.framerate_num / this.header.framerate_den).toFixed(4)} Hz) | ${fc} fr`;
    this.resInfo.textContent = `${this.header.width}×${this.header.height}${resSuffix}`;
    // Multi-resolution files: show the mode currently on screen.
    this.renderer.onFrameSizeChange = (w, h) => {
      this.resInfo.textContent = `${w}×${h}${resSuffix}`;
    };
    this.setStatus("Loaded");
    await this.showFrame(0);
    this.renderer.resize();
    this._logPerfProfile();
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
      this.timeline.scheduleCurrent();
      this.timeline.drain();
      // The current GOP's audio may still be decoding (typical right after a
      // load or seek on large GOPs). If so, gate frame advancement until it
      // lands (playLoop idles, the audio-ready callback releases via
      // the timeline's audio-ready handler, and a timeout is the fallback
      // audio never arrives). Without the gate the video runs ahead of the
      // sound and the timeline anchor silently skips the beginning.
      this.timeline.openGate();
      this.startPlayLoop();
    } else {
      // Suspend the AudioContext so a paused video doesn't keep playing out
      // up to a full GOP of audio.
      this.timeline.stopBackground();
      this.audio.pause();
      this.timeline.releaseGate();
    }
  }


  /** Start (or restart) the play loop. Does NOT clear the audio gate — the
   *  loop idles while `timeline.waitingForAudio` is set, so callers must open
   *  the gate explicitly via `timeline.openGate()`. */
  private startPlayLoop(): void {
    this._perfConsole.start();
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







  /** Stop playback and suspend audio. Centralises the `playing=false`
   *  transition so every pause path (transport buttons, keyboard arrows,
   *  scrubber, track switch, export) also stops the audio. */
  private pause(): void {
    this._perfConsole.emit();
    this._perfConsole.stop();
    this.playing = false;
    this.updatePlayButton();
    this.timeline.stopBackground();
    this.audio.pause();
    this.timeline.releaseGate();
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
    if (this.timeline.waitingForAudio) {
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
          this.timeline.openGate();
          this.lastFrameTime = performance.now();
          this.animId = requestAnimationFrame(() => this.playLoop());
          return;
        }
        // No playlist: loop to start. A loop restart is a hard seek back to
        // frame 0: re-anchor the audio timeline so the re-scheduled GOPs
        // land on a fresh epoch instead of colliding with the stale one
        // (which produced overlapping/doubled audio at every loop point).
        this.timeline.reset();
        this.currentFrame = 0;
        // The re-decode of GOP 0 takes a moment on large files — hold frame
        // advancement until its audio is scheduled so the restart is seamless.
        this.timeline.openGate();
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

  /** Frames in one ←/→ press: 5 s at the file's own framerate. */
  private seekStepFrames(): number {
    const num = this.header?.framerate_num ?? 0;
    const den = this.header?.framerate_den ?? 0;
    return num > 0 && den > 0 ? Math.round((5 * num) / den) : 0;
  }

  private seekTo(frame: number): void {
    const max = this.decoder.frameCount;
    frame = Math.max(0, Math.min(max > 0 ? max - 1 : 0, frame));
    if (frame === this.currentFrame) return;
    this.timeline.reset();
    this.currentFrame = frame;
    // A seek made while playing must not let the video run ahead of the
    // seek target's audio (same anchor-skip problem as startup).
    if (this.playing) this.timeline.openGate();
    this.pendingShowFrame = this.pendingShowFrame.then(() =>
      this.showFrame(frame).catch((e) => {
        this.setStatus(`Decode error: ${e.message}`);
      })
    );
  }



  /** Current numbers for one console summary line, or null when there is
   *  nothing meaningful yet. */
  private _perfSnapshot(): PerfSnapshot | null {
    if (!this.header || this._decodeTimes.length === 0) return null;
    return {
      frame: this.currentFrame,
      fps: this.header.framerate_den > 0
        ? this.header.framerate_num / this.header.framerate_den
        : 0,
      decodeTimes: this._decodeTimes,
      renderTimes: this._renderTimes,
      presentTimes: this._presentTimes,
      gopStats: gopTraceStats(),
      bandwidthEstimate: this.decoder.bandwidthEstimate,
      gopCacheSize: this.decoder.gopCacheSize,
      frameQueueLen: this.decoder.frameQueueLength,
    };
  }

  /** Log the one-time session profile, once the first frame is drawn. */
  private _logPerfProfile(): void {
    if (!this.header) return;
    const gpu = this.renderer.debugInfo();
    const store = this.renderer.backingStore;
    this._perfConsole.logProfile({
      gpuRenderer: gpu.renderer,
      gpuVendor: gpu.vendor,
      maxTextureSize: gpu.maxTextureSize,
      videoW: this.header.width,
      videoH: this.header.height,
      fps: this.header.framerate_den > 0
        ? this.header.framerate_num / this.header.framerate_den
        : 0,
      pixelFormat: pixelFormatLabel(this.header.pixel_format),
      compression: compressionLabel(this.header.compression),
      audio: this.header.audio_codec !== 0
        ? `${audioLabel(this.header.audio_codec)} · ${this.header.audio_channels}ch · ${this.header.audio_sample_rate} Hz`
        : "none",
      decoderLabel: "Web Worker",
      streaming: this.decoder.streaming,
      audioBackend: this.decoder.audioBackend,
      scalingMode: this.renderer.scalingMode,
      crtPreset: this.renderer.crtDeluxe ? `deluxe:${this.renderer.crtDeluxe.preset}` : this.renderer.crtPreset,
      pixelAspect: this.renderer.pixelAspectRatio,
      canvasW: store.w,
      canvasH: store.h,
      devicePixelRatio: typeof window === "undefined" ? 1 : window.devicePixelRatio,
    });
  }

  /** Append to a rolling latency window, dropping the oldest sample past
   *  `TIMING_WINDOW`. Mutates in place: the overlay controller holds a
   *  reference to the array, not a copy. */
  private _pushTiming(window: number[], ms: number): void {
    window.push(ms);
    if (window.length > TIMING_WINDOW) window.shift();
  }

  /** Record how long the frame issued at `t0` took to reach the screen.
   *  One sample in flight at a time — see the watch view's copy. */
  private _measurePresentation(t0: number): void {
    if (this._presentPending) return;
    this._presentPending = true;
    requestAnimationFrame(() => {
      this._presentPending = false;
      this._pushTiming(this._presentTimes, performance.now() - t0);
    });
  }

  /** @param sequential True only when the playback loop is advancing to the
   *   next frame. Lets `AudioPlayer` keep the running source instead of
   *   inferring "sequential vs seek" from wall-clock spacing, which
   *   misfires once frames take longer than 50 ms (CPU throttling). */
  private async showFrame(index: number, sequential = false): Promise<void> {
    if (!this.header) return;

    try {
      // Use `decodeFrameAt()` to receive the per-GOP dims
      // alongside the pixel buffer, so the WebGL texture + canvas can
      // resize when the underlying container's GOPs carry different
      // dimensions (multi-res files with per-GOP dimensions). `decodeFrame`
      // (Promise<Uint8Array>) remains in the API but only returns the
      // pixel buffer — single-res callers can keep using it.
      const t0 = performance.now();
      const dec = await this.decoder.decodeFrameAt(index);
      const decodeMs = performance.now() - t0;
      const tRender = performance.now();
      this.renderer.uploadFrame(dec.pixels, dec.width, dec.height);
      this._pushTiming(
        this._renderTimes,
        this.renderer.timing.uploadMs + this.renderer.timing.drawMs,
      );
      this._measurePresentation(tRender);
      this.scrubber.value = String(index);
      this.frameInfo.textContent = `Frame ${index + 1} / ${this.decoder.frameCount}`;

      // Track decode timing for live stats in details overlay.
      this._pushTiming(this._decodeTimes, decodeMs);

      // Keep the details overlay live during playback.
      this.overlay.render();

      // Only start audio while playing. Scrubbing / frame-stepping while
      // paused must stay silent — starting a new source per step would
      // audibly play every GOP crossed.
      const audio = this.decoder.lastAudio;
      if (this.playing && !dec.audioPcm && audio && audio.length > 0) {
        const gopStart = this.decoder.lastAudioStartFrame;
        const offset = gopAudioOffset(index, gopStart, this.header!);
        // Legacy FLAC only: the guard above excludes PCM, which goes through
        // scheduleGop on the shared timeline instead.
        this.audio.play(audio, offset, {
          sequential,
          audioKey: `${this.decoder.lastAudioStartFrame}:${audio.byteLength}:compressed`,
          startFrame: this.decoder.lastAudioStartFrame,
        });
      }

      // Keep the fetch + decode-ahead pipeline warm. `Decoder` primes it once
      // per GOP-boundary crossing on its own, but that single attempt can be
      // skipped (bytes not landed yet, the decoded-pixel ceiling, an in-flight
      // duplicate) and without a retry the skip is permanent for that GOP —
      // its boundary then falls back to a synchronous decode. `refreshPrefetch`
      // is documented as "call periodically during playback" and watch.ts has
      // always done so from here; this view did not, which is the kind of
      // divergence duplicated code accumulates.
      if (this.decoder.streaming) {
        this.decoder.refreshPrefetch();
      }
    } catch (e: any) {
      this.setStatus(`Decode error: ${e.message}`);
    }
  }

  // ── Details overlay (merged video info + performance + cache) ────

  /** Toggle the details overlay. */

  /** Rebuild the details overlay content. */


  // ── PNG export ──────────────────────────────────────────────────────

  /** Export all frames as a ZIP of images (AVIF with PNG fallback). */
  private toggleFullscreen(): void {
    const canvas = document.getElementById("canvas");
    if (document.fullscreenElement) {
      document.exitFullscreen();
    } else if (canvas) {
      canvas.requestFullscreen();
    }
  }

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
        // Arrow-key seeking keeps playing, like the scrubber (native behaviour).
        // A whole 5 s step, not one frame: one pressed arrow that moves a
        // single frame reads as a broken key.
        case "ArrowRight": this.seekTo(Math.min(max > 0 ? max - 1 : 0, this.currentFrame + this.seekStepFrames())); break;
        case "ArrowLeft": this.seekTo(Math.max(0, this.currentFrame - this.seekStepFrames())); break;
        case "f":
        case "F":
          if (!e.ctrlKey) this.toggleFullscreen();
          break;
        case "F1": e.preventDefault(); this.overlay.toggle(); break;
        default: if (this.display.handleKey(e)) e.preventDefault();
      }
    };
  }

  /**
   * Clean up animation frames, audio, and event listeners before the player
   * is removed from the DOM by a route change. Called from main.ts.
   */
  destroy(): void {
    this.playing = false;
    this._perfConsole.stop();
    this.timeline.clearPending();
    this.timeline.releaseGate();
    cancelAnimationFrame(this.animId);
    this.timeline.stopBackground();
    // Detach the window/document listeners FIRST so no handler can fire
    // mid-teardown while the renderer and decoder are being disposed.
    document.removeEventListener("keydown", this.boundKeydown);
    window.removeEventListener("resize", this._onResize);
    window.removeEventListener("focus", this._onWindowFocus);
    window.removeEventListener("blur", this._onWindowBlur);
    document.removeEventListener("visibilitychange", this._onVisibilityChange);
    document.removeEventListener("fullscreenchange", this._onFullscreenChange);
    this.display.destroy();
    this._chromeIdleDetach?.();
    if (this._audioTraceCleanup) {
      this._audioTraceCleanup();
      this._audioTraceCleanup = null;
    }
    if (this._fetchTraceCleanup) {
      this._fetchTraceCleanup();
      this._fetchTraceCleanup = null;
    }
    if (this._gopTraceCleanup) {
      this._gopTraceCleanup();
      this._gopTraceCleanup = null;
    }
    this.audio.close();
    // Release the WebGL context — browsers cap live contexts and force-lose
    // the oldest past the limit, so every /player visit that skips this
    // leaks a context and its GPU memory.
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
