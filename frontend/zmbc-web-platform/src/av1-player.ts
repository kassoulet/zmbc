import "./simple-player.css";
import { attachChromeIdle } from "./chrome-idle";
import "./av1-player.css";
/**
 * `/player?url=…` for an **AV1 + Opus Matroska rendition** — the browser side
 * of the platform's AV1 rendition (AV1.md phase B).
 *
 * ## How a URL gets here
 *
 * `main.ts` asks `./av1-probe` before building the `.zmbc` player: a URL whose
 * first four bytes are the EBML magic is a Matroska file, which the wasm
 * decoder cannot open and this view can. Everything else keeps the exact
 * behaviour it had. Nothing about the catalogue is involved — the route already
 * accepts an arbitrary media URL, which is what makes this testable today,
 * before an `av1_mkv` row is ever listed.
 *
 * ## Two playback paths
 *
 * `Av1MkvPlayer` demuxes and decodes through WebCodecs, which is the path that
 * keeps our byte-bounded range fetching. When the engine reports
 * `kind: "fallback"` — no `VideoDecoder`, or the stream's AV1 configuration is
 * not decodable here — this view plays the same URL in a native `<video>`.
 * That is the compatibility floor: measured to work for Matroska AV1 + Opus in
 * Chromium and Firefox, and the only path for a device with no AV1 hardware
 * decoder (Safari on older Apple hardware), where no JavaScript can help.
 *
 * ## Conventions
 *
 * The routed view registers `__av1Cleanup` for `main.ts` to call on navigation,
 * frees the wasm/WebCodecs objects it created (`destroy()`), and reads no
 * `window.ZMBC_*` value directly.
 */
import {
  DisplayControls,
  crtOptionsHtml,
  scaleOptionsHtml,
} from "zmbc-web-player-shared/display-controls";
import { Renderer } from "zmbc-web-player-shared/renderer";
import { Av1MkvPlayer, type Av1PlayerStatus } from "zmbc-web-player-shared/av1-mkv-player";
import { formatLatencyStats } from "zmbc-web-player-shared/details-overlay";
import { escapeHtml } from "zmbc-web-player-shared/dom";
import { isCrtEnabled } from "./features";
import { traceWatch } from "./watch-trace";
import {
  BUFFER_PLOT_SAMPLE_MS,
  BufferHealthTrace,
  bufferPlotHtml,
  drawBufferHealthPlot,
  formatBufferAhead,
  formatDropRate,
} from "./av1-perf";

const AV1_PLAYER_HTML = `
  <div id="viewport">
    <canvas id="canvas" tabindex="0" role="button" aria-label="Play video"></canvas>
    <video id="av1-fallback" controls playsinline hidden></video>
    <div id="details-overlay" class="details-overlay" style="display:none"></div>
  </div>
  <div id="controls">
    <div id="control-bar">
      <button id="btn-play">▶ Play</button>
      <input type="range" id="scrubber" min="0" max="1000" value="0" step="1"
             aria-label="Seek" />
      <span id="frame-info">0:00 / 0:00</span>
      <span id="res-info"></span>
      <div class="scale-method" title="How the low-res frame is upscaled to the viewport">
        <label for="sel-scale" class="scale-method-label">Scale method</label>
        <select id="sel-scale" class="control-select" title="Scale method">${scaleOptionsHtml()}</select>
        <button id="btn-aspect" class="control-btn aspect-btn" hidden></button>
      </div>
      <button id="btn-fullscreen" class="control-btn" title="Toggle Fullscreen"
              aria-label="Toggle Fullscreen">⛶</button>
      <label for="s-volume" class="volume-label" id="s-volume-label" title="Volume">🔊</label>
      <input type="range" id="s-volume" class="volume-slider" min="0" max="1" step="0.05"
             value="1" title="Volume" />
      ${isCrtEnabled() ? `<label class="crt-label" for="sel-crt">CRT:</label>
      <select id="sel-crt" title="CRT emulation (C)">
        ${crtOptionsHtml()}
      </select>
      <button id="btn-crt-settings" class="control-btn" title="CRT Deluxe settings"
              aria-label="CRT Deluxe settings" hidden>⚙</button>
      <div id="s-crt-panel" class="crt-panel" hidden></div>` : ""}
    </div>
    <div id="status">
      <span id="status-text">Loading…</span>
    </div>
  </div>
`;

interface Av1View {
  cleanup(): void;
}

/** Watch-page chrome. The `/player` route passes none: that view is the whole
 *  page and has nowhere to go back to. */
interface Av1ViewOptions {
  /** Production title, shown in a header above the picture. */
  title?: string;
  /** Where the header's back button goes. */
  onBack?: () => void;
}

/** The `.zmbc` watch header, minus the parts this view has no source for
 *  (metadata tags, Pouët link, studio and auth buttons). */
function headerHtml(title: string): string {
  return `
  <header class="watch-header">
    <button id="back" class="back-btn" aria-label="Back">←</button>
    <div class="watch-headline">
      <span class="watch-title" id="watch-title" title="title: ${escapeHtml(title)}">${escapeHtml(title)}</span>
    </div>
    <span class="watch-header-spacer" aria-hidden="true"></span>
  </header>`;
}

function formatTime(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "0:00";
  const whole = Math.floor(seconds);
  const mins = Math.floor(whole / 60);
  const secs = whole % 60;
  return `${mins}:${secs.toString().padStart(2, "0")}`;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/** Bytes per second as MB/s — the unit a viewer compares with their link. */
function formatRate(bytesPerSec: number): string {
  if (!Number.isFinite(bytesPerSec) || bytesPerSec <= 0) return "unknown speed";
  return `${(bytesPerSec / (1024 * 1024)).toFixed(1)} MB/s`;
}

/** One row in the F1 details overlay (same markup as the shared overlay). */
function detailRow(label: string, value: string): string {
  return (
    `        <div class="details-row">\n` +
    `          <span class="details-label">${label}</span>\n` +
    `          <span class="details-value">${value}</span>\n` +
    `        </div>\n`
  );
}

type DetailsTab = "video" | "stream" | "performance" | "cache" | "memory";

const DETAILS_TABS: [DetailsTab, string][] = [
  ["video", "Video"],
  ["stream", "Stream"],
  ["performance", "Performance"],
  ["cache", "Cache"],
  ["memory", "Memory"],
];

/**
 * Mount the AV1 player into `root` and return its teardown.
 *
 * Loading is asynchronous and the route can change while it runs, so every
 * continuation checks `destroyed` before touching the DOM — the same
 * discipline the lazy-route loader uses.
 */
export function renderAv1Player(
  container: HTMLElement,
  url: string,
  options: Av1ViewOptions = {},
): Av1View {
  container.innerHTML = (options.title ? headerHtml(options.title) : "") + AV1_PLAYER_HTML;
  container.className = "simple-player";
  if (options.title) {
    document.getElementById("back")?.addEventListener("click", () => options.onBack?.());
  }

  const canvas = document.getElementById("canvas") as HTMLCanvasElement;
  const video = document.getElementById("av1-fallback") as HTMLVideoElement;
  const btnPlay = document.getElementById("btn-play") as HTMLButtonElement;
  const scrubber = document.getElementById("scrubber") as HTMLInputElement;
  const frameInfo = document.getElementById("frame-info") as HTMLSpanElement;
  const resInfo = document.getElementById("res-info") as HTMLSpanElement;
  const statusText = document.getElementById("status-text") as HTMLSpanElement;
  const volume = document.getElementById("s-volume") as HTMLInputElement;
  const volumeLabel = document.getElementById("s-volume-label") as HTMLElement;
  const btnFullscreen = document.getElementById("btn-fullscreen") as HTMLButtonElement;
  const detailsOverlay = document.getElementById("details-overlay") as HTMLElement;

  let destroyed = false;
  let durationSecs = 0;
  /** True while the user drags the scrubber, so `onTime` does not fight them. */
  let scrubbing = false;
  /** Latest ready status, for the F1 overlay. Null until the head is read. */
  let readyStatus: Extract<Av1PlayerStatus, { kind: "ready" }> | null = null;
  /** Why `<video>` took over, when it did; the overlay reports the handover. */
  let fallbackReason: string | null = null;
  let detailsVisible = false;
  let lastDetailsRender = 0;
  let activeDetailsTab: DetailsTab = "video";
  /** Buffer readings behind the Performance tab's plot. Sampled on a timer,
   *  not on render, so opening the overlay shows the history that produced the
   *  stutter the viewer just saw. */
  const bufferTrace = new BufferHealthTrace();

  const renderer = new Renderer(canvas);
  const player = new Av1MkvPlayer(renderer, {
    onStatus: (status) => applyStatus(status),
    // The head read measured a link too slow to stream this file: the engine
    // is downloading the whole object and will play it from memory. Say so
    // while it waits — the `ready` status that follows replaces this line.
    onSlowLink: ({ measuredBps, requiredBps }) => {
      setStatusText(
        `Your connection (${formatRate(measuredBps)}) is too slow to stream this video ` +
          `(it needs about ${formatRate(requiredBps)}). Downloading it for uninterrupted playback…`,
      );
    },
    onTime: (seconds) => {
      if (destroyed || scrubbing) return;
      scrubber.value = String(Math.round(seconds * 1000));
      frameInfo.textContent = `${formatTime(seconds)} / ${formatTime(durationSecs)}`;
      // The fetch counters are live; refresh them a few times a second rather
      // than rebuilding the markup on every presented frame.
      if (detailsVisible && performance.now() - lastDetailsRender > 250) renderDetails();
    },
    onEnded: () => {
      btnPlay.textContent = "▶ Play";
    },
    onError: (message) => {
      statusText.textContent = message;
    },
  });

  // Sample the decoded-ahead buffer for the plot. It has to run whether or
  // not the overlay is open: the interesting part of a buffer-health trace is
  // the dip that already happened, and a trace that starts when someone
  // presses F1 cannot show it.
  const bufferTimer = window.setInterval(() => {
    if (destroyed || !readyStatus) return;
    bufferTrace.record(performance.now(), player.bufferAheadSecs, player.framesDropped);
  }, BUFFER_PLOT_SAMPLE_MS);

  /** Build the F1 overlay from what the engine actually did: the container's
   *  codecs and geometry, the seek index it found, and the bytes the bounded
   *  range fetches consumed. Tabs mirror the `.zmbc` overlay's, with the
   *  fields this engine actually has. */
  const renderDetails = (): void => {
    if (!detailsVisible || destroyed) return;
    lastDetailsRender = performance.now();

    if (fallbackReason) {
      delete detailsOverlay.dataset.tab;
      detailsOverlay.innerHTML =
        `      <div class="details-section">\n` +
        `        <div class="details-section-title">AV1</div>\n` +
        detailRow("Playback", "Native &lt;video&gt; (WebCodecs unavailable)") +
        detailRow("Reason", escapeHtml(fallbackReason)) +
        `      </div>\n`;
      return;
    }
    if (!readyStatus) {
      delete detailsOverlay.dataset.tab;
      detailsOverlay.innerHTML =
        `      <div class="details-section">\n` +
        `        <div class="details-section-title">AV1</div>\n` +
        detailRow("Status", "Loading…") +
        `      </div>\n`;
      return;
    }

    const s = readyStatus;
    const times = player.frameTimes;
    const meanFrameMs =
      times.length > 0 ? times.reduce((a, b) => a + b, 0) / times.length : null;
    const upload = player.uploadTiming;
    const mem = (performance as any).memory;

    const panels: Record<DetailsTab, string[]> = {
      video: [
        detailRow("Container", "Matroska (AV1 + Opus)"),
        detailRow("Video codec", `AV1 · ${escapeHtml(s.codec)}`),
        detailRow("Resolution", `${s.width} × ${s.height}`),
        detailRow("Duration", formatTime(s.durationSecs)),
        s.frameDurationMs
          ? detailRow("Frame interval", `${s.frameDurationMs.toFixed(2)} ms`)
          : "",
        detailRow(
          "Audio",
          s.audio
            ? `Opus · ${s.audio.channels}ch · ${s.audio.sampleRate} Hz`
            : "None",
        ),
      ],
      stream: [
        detailRow("Mode", player.sourceMode === "local" ? "Local download (in memory)" : "Bounded range requests"),
        detailRow(
          "Decoder",
          (s.softwareDecode ? "dav1d (wasm, software)" : "WebCodecs VideoDecoder") +
            (s.hasAudio ? " + AudioDecoder" : ""),
        ),
        detailRow(
          "Seek index",
          player.indexedKeyframes > 0
            ? `${player.indexedKeyframes} keyframes (Cues)`
            : "no Cues — walking clusters",
        ),
        detailRow("Requests", String(player.requestCount)),
        detailRow("Fetched", formatBytes(player.bytesFetched)),
        detailRow("Head read", formatBytes(s.headBytes)),
      ],
      performance: [
        detailRow("Frame render", formatLatencyStats(times)),
        detailRow(
          "Upload · draw",
          `${upload.uploadMs.toFixed(2)} ms · ${upload.drawMs.toFixed(2)} ms`,
        ),
        detailRow(
          "Frame budget",
          s.frameDurationMs && meanFrameMs !== null
            ? `${((meanFrameMs / s.frameDurationMs) * 100).toFixed(0)}% of ` +
              `${s.frameDurationMs.toFixed(2)} ms`
            : "—",
        ),
        // The two numbers that say whether the player actually kept up: lost
        // frames, and how much decoded video is in hand right now.
        detailRow("Dropped frames", formatDropRate(player.framesDropped, player.framesPresented)),
        detailRow(
          "Buffer ahead",
          formatBufferAhead(
            player.bufferAheadSecs,
            player.bufferedFrameCount,
            player.readAheadBudgetFrames,
          ),
        ),
        bufferPlotHtml(),
        detailRow(
          "Position",
          `${formatTime(player.currentTimeSecs)} / ${formatTime(s.durationSecs)}`,
        ),
        detailRow("State", player.isPlaying ? "playing" : "paused"),
      ],
      cache: [
        detailRow("Decoded frames", String(player.bufferedFrameCount)),
        detailRow("Pending decodes", String(player.pendingDecodeCount)),
        detailRow("Keyframes walked", String(player.walkedKeyframeCount)),
        detailRow("Cues entries", String(player.indexedKeyframes)),
        detailRow("RGBA buffer", formatBytes(player.rgbaBytes)),
        detailRow("Fetched", formatBytes(player.bytesFetched)),
      ],
      memory: [
        detailRow("JS heap used", mem ? formatBytes(mem.usedJSHeapSize) : "—"),
        detailRow("JS heap total", mem ? formatBytes(mem.totalJSHeapSize) : "—"),
        detailRow("JS heap limit", mem ? formatBytes(mem.jsHeapSizeLimit) : "—"),
        detailRow("Frame buffer", formatBytes(player.rgbaBytes)),
        detailRow(
          "Decoded frames",
          `${player.bufferedFrameCount} ` +
            `(~${formatBytes(player.bufferedFrameCount * s.width * s.height * 4)})`,
        ),
      ],
    };

    const tabBar = DETAILS_TABS.map(
      ([tab, label]) =>
        `<button class="details-tab${activeDetailsTab === tab ? " active" : ""}" ` +
        `data-tab="${tab}">${label}</button>`,
    ).join("");
    const tabPanels = DETAILS_TABS.map(
      ([tab]) =>
        `<div class="details-tab-panel${activeDetailsTab === tab ? " active" : ""}" ` +
        `data-tab="${tab}">${panels[tab].join("")}</div>`,
    ).join("");

    const html =
      `      <div class="details-tabs">\n` +
      `        <div class="details-tab-bar">${tabBar}</div>\n` +
      tabPanels +
      `      </div>\n`;

    // Rebuilding the markup restarts the panel's fade-in, which at four
    // refreshes a second reads as flicker. While the structure is unchanged
    // (same tab, same rows) only the values that differ are written.
    const next = document.createElement("template");
    next.innerHTML = html;
    const cur = detailsOverlay.querySelectorAll(".details-value");
    const upd = next.content.querySelectorAll(".details-value");
    if (cur.length === upd.length && cur.length > 0 && detailsOverlay.dataset.tab === activeDetailsTab) {
      upd.forEach((el, i) => {
        if (cur[i].innerHTML !== el.innerHTML) cur[i].innerHTML = el.innerHTML;
      });
      drawPlot();
      return;
    }
    detailsOverlay.innerHTML = html;
    detailsOverlay.dataset.tab = activeDetailsTab;
    drawPlot();
  };

  /** Paint the buffer-health plot, when the Performance tab is on screen. The
   *  canvas lives inside the tab's markup, so it is recreated by a tab switch
   *  and has to be redrawn after every render. */
  const drawPlot = (): void => {
    if (!detailsVisible || destroyed) return;
    const plot = document.getElementById("av1-buffer-plot") as HTMLCanvasElement | null;
    if (!plot) return;
    const budgetSecs =
      (player.readAheadBudgetFrames * (player.frameIntervalMs ?? 0)) / 1000;
    drawBufferHealthPlot(plot, bufferTrace.series, budgetSecs);
  };

  const toggleDetails = (): void => {
    detailsVisible = !detailsVisible;
    detailsOverlay.style.display = detailsVisible ? "block" : "none";
    if (detailsVisible) renderDetails();
  };

  const onDetailsKeydown = (event: KeyboardEvent): void => {
    if (event.key !== "F1") return;
    event.preventDefault();
    toggleDetails();
  };
  document.addEventListener("keydown", onDetailsKeydown);

  // Delegated: `renderDetails` rebuilds the panel markup, so per-button
  // listeners would be thrown away on the next refresh. `pointerdown` rather
  // than `click` so a refresh between press and release cannot eat the click.
  detailsOverlay.addEventListener("pointerdown", (event) => {
    const target = (event.target as HTMLElement).closest<HTMLElement>(".details-tab");
    const tab = target?.dataset.tab as DetailsTab | undefined;
    if (!tab) return;
    activeDetailsTab = tab;
    renderDetails();
  });

  const display = new DisplayControls({
    renderer,
    scaleSelect: document.getElementById("sel-scale") as HTMLSelectElement | null,
    crtSelect: isCrtEnabled()
      ? (document.getElementById("sel-crt") as HTMLSelectElement | null)
      : null,
    aspectButton: document.getElementById("btn-aspect") as HTMLButtonElement | null,
    crtSettingsButton: document.getElementById("btn-crt-settings") as HTMLButtonElement | null,
    crtPanel: document.getElementById("s-crt-panel"),
    crtEnabled: isCrtEnabled(),
    // Scale, aspect and CRT are applied by the renderer at draw time, so the
    // frame already on screen only needs re-uploading.
    redraw: () => player.redraw(),
    notify: (message) => {
      statusText.textContent = message;
    },
  });

  const setStatusText = (message: string): void => {
    if (!destroyed) statusText.textContent = message;
  };

  /** Once the engine has yielded to `<video>`, the DOM belongs to the element. */
  const useFallbackVideo = (reason: string): void => {
    canvas.hidden = true;
    video.hidden = false;
    video.src = url;
    video.volume = Number(volume.value);
    scrubber.disabled = true;
    btnPlay.textContent = "▶ Play";
    // `video.onTimeUpdate` drives the same controls the engine does.
    setStatusText(`Playing natively in <video> — ${reason}`);
  };

  const applyStatus = (status: Av1PlayerStatus): void => {
    if (destroyed) return;
    if (status.kind === "loading") {
      readyStatus = null;
      fallbackReason = null;
      setStatusText("Loading…");
      renderDetails();
      return;
    }
    if (status.kind === "fallback") {
      readyStatus = null;
      fallbackReason = status.reason;
      useFallbackVideo(status.reason);
      renderDetails();
      return;
    }
    if (status.kind === "error") {
      setStatusText(status.message);
      return;
    }
    readyStatus = status;
    fallbackReason = null;
    durationSecs = status.durationSecs;
    scrubber.max = String(Math.max(1, Math.round(durationSecs * 1000)));
    const resSuffix = ` · ${status.codec}` + (status.hasAudio ? " · Opus" : " · no audio");
    resInfo.textContent = `${status.width}×${status.height}${resSuffix}`;
    // Several video modes in one file: show the mode currently on screen.
    renderer.onFrameSizeChange = (w, h) => {
      resInfo.textContent = `${w}×${h}${resSuffix}`;
    };
    frameInfo.textContent = `0:00 / ${formatTime(durationSecs)}`;
    setStatusText(
      `${status.softwareDecode ? "AV1 in dav1d (wasm)" : "AV1 in WebCodecs"} · ${status.width}×${status.height} · ` +
        `${formatTime(durationSecs)} · head ${status.headBytes} B · F1 for details`,
    );
    renderDetails();
  };

  const togglePlay = (): void => {
    if (!video.hidden) {
      if (video.paused) {
        // One watch per video per page load; the helper dedupes.
        traceWatch(url);
        void video.play();
      } else video.pause();
      return;
    }
    if (player.isPlaying) {
      player.pause();
      btnPlay.textContent = "▶ Play";
    } else {
      traceWatch(url);
      player.play();
      btnPlay.textContent = "❚❚ Pause";
    }
  };

  btnPlay.addEventListener("click", togglePlay);
  canvas.addEventListener("click", togglePlay);
  canvas.addEventListener("keydown", (event) => {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      togglePlay();
    }
  });

  scrubber.addEventListener("pointerdown", () => {
    scrubbing = true;
  });
  const endScrub = (): void => {
    if (!scrubbing) return;
    scrubbing = false;
    player.seek(Number(scrubber.value) / 1000);
  };
  scrubber.addEventListener("pointerup", endScrub);
  scrubber.addEventListener("change", endScrub);
  scrubber.addEventListener("input", () => {
    // Show where the scrubber is while dragging, without seeking yet.
    frameInfo.textContent = `${formatTime(Number(scrubber.value) / 1000)} / ${formatTime(durationSecs)}`;
  });

  volume.addEventListener("input", () => {
    const value = parseFloat(volume.value);
    player.audio.volume = value;
    video.volume = value;
    volumeLabel.textContent = value < 0.01 ? "🔇" : value < 0.4 ? "🔉" : "🔊";
  });

  /** Fullscreen whatever is showing the picture: the canvas while the
   *  WebCodecs path draws, the `<video>` once the engine fell back to it. */
  const toggleFullscreen = (): void => {
    const target: HTMLElement = video.hidden ? canvas : video;
    if (document.fullscreenElement) void document.exitFullscreen();
    else void target.requestFullscreen?.();
  };
  btnFullscreen.addEventListener("click", toggleFullscreen);

  /** Seconds one ←/→ press seeks. */
  const SEEK_STEP_SECS = 5;

  /** Seek by `secs` on whichever path is live, clamped to the media. */
  const seekBy = (secs: number): void => {
    if (!video.hidden) {
      const end = Number.isFinite(video.duration) ? video.duration : 0;
      const target = video.currentTime + secs;
      video.currentTime = Math.max(0, end > 0 ? Math.min(target, end) : target);
      return;
    }
    const target = Math.max(0, Math.min(player.currentTimeSecs + secs, Math.max(0, durationSecs)));
    player.seek(target);
  };

  /** Transport keys, matching the `.zmbc` player: Space play/pause, ←/→ seek
   *  5 s, F fullscreen. On `document` so the picture needs no focus; a
   *  focused control keeps its own keys, and an already-handled key (the
   *  canvas' own Space) is left alone so it cannot toggle twice. */
  const onTransportKeydown = (event: KeyboardEvent): void => {
    if (event.defaultPrevented) return;
    const target = event.target as HTMLElement | null;
    if (target && /^(INPUT|SELECT|TEXTAREA|BUTTON)$/.test(target.tagName)) return;
    switch (event.key) {
      case " ":
        event.preventDefault();
        togglePlay();
        break;
      case "ArrowLeft":
        event.preventDefault();
        seekBy(-SEEK_STEP_SECS);
        break;
      case "ArrowRight":
        event.preventDefault();
        seekBy(SEEK_STEP_SECS);
        break;
      case "f":
      case "F":
        if (!event.ctrlKey) toggleFullscreen();
        break;
      default:
        break;
    }
  };
  document.addEventListener("keydown", onTransportKeydown);

  // `<video>` drives its own transport; mirror it into the same controls.
  const onVideoTime = (): void => {
    if (scrubbing) return;
    scrubber.value = String(Math.round(video.currentTime * 1000));
    frameInfo.textContent = `${formatTime(video.currentTime)} / ${formatTime(video.duration || 0)}`;
  };
  video.addEventListener("timeupdate", onVideoTime);
  video.addEventListener("play", () => {
    // The fallback `<video>` starts from its own native controls too.
    traceWatch(url);
    btnPlay.textContent = "❚❚ Pause";
  });
  video.addEventListener("pause", () => {
    btnPlay.textContent = "▶ Play";
  });

  const onResize = (): void => renderer.resize();
  window.addEventListener("resize", onResize);

  const detachChromeIdle = attachChromeIdle(container, () => player.isPlaying);
  let cleanedUp = false;
  const view: Av1View = {
    cleanup(): void {
      if (cleanedUp) return;
      cleanedUp = true;
      destroyed = true;
      window.removeEventListener("resize", onResize);
      document.removeEventListener("keydown", onDetailsKeydown);
      document.removeEventListener("keydown", onTransportKeydown);
      window.clearInterval(bufferTimer);
      detachChromeIdle();
      player.destroy();
      display.destroy();
      video.pause();
      video.removeAttribute("src");
      video.load();
    },
  };
  // The teardown convention for a routed view (CONTRIBUTING → "View teardown").
  // This is a variant of the `/player` route rather than a route of its own, so
  // `main.ts` reaches it through this key exactly as it does the other views.
  (container as any).__av1Cleanup = () => view.cleanup();

  const path = (() => {
    try {
      return new URL(url, location.href).pathname;
    } catch {
      return url;
    }
  })();
  // Before the open, not after: when WebCodecs is missing `open()` resolves
  // synchronously (its early return has no await), so a status written after
  // the call would overwrite the fallback notice it had just produced.
  setStatusText(`Loading ${path}…`);
  void player.open(url);

  return view;
}
