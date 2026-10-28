/**
 * Encode view — AVI-to-ZMBC encoder with drag-drop, settings, progress, and download.
 *
 * Uses a Web Worker to run `encode_avi()` off the main thread so the UI stays
 * responsive during long encodes on large files.
 */

import { formatSize, setupDropZone } from "zmbc-web-player-shared/dom-helpers";
import init, {
  probe_avi_details,
  type AviMetadata,
} from "zmbc-encoder-wasm";
import { navigate } from "./router";
import { renderAuthButton } from "./auth";
import {
  compressionMode,
  describeTranscodeSettings,
  audioCodecMode,
  hasForcedTranscodeSettings,
  resolveTranscodeSettings,
  type TranscodeSettings,
} from "./transcode-config";
import {
  hideStreamProgress,
  initialStreamView,
  paintStreamProgress,
  streamProgressFor,
  type EncodeProgressMessage,
} from "./transcode-progress";

// ── Constants ──────────────────────────────────────────────────────────

/** Built-in code defaults, used when no `ZMBC_TRANSCODE_*` config is set. */
const CODE_DEFAULTS: TranscodeSettings = {
  compression: "zstd",
  zstdLevel: 19,
  gopSize: 255,
  audioCodec: "flac",
  flacLevel: 5,
  opusBitrate: 128,
};

/** Effective settings for this page: forced > configured defaults > code defaults. */
const effectiveSettings = (): TranscodeSettings =>
  resolveTranscodeSettings(CODE_DEFAULTS);

/** Warn when estimated peak wasm heap exceeds this threshold. */
const MEM_WARN_THRESHOLD = 800 * 1024 * 1024; // 800 MB
/** Strong warning (potentially dangerous) above this threshold. */
const MEM_DANGER_THRESHOLD = 1.5 * 1024 * 1024 * 1024; // 1.5 GB
/** Overhead multiplier to account for encoder scratch buffers, output buffer, etc. */
const MEM_OVERHEAD = 1.2;
/** Worst-case bytes per pixel (XRGB8888 = 4 Bpp). */
const WORST_CASE_BPP = 4;

// ── State ──────────────────────────────────────────────────────────────

interface EncodeState {
  aviBytes: Uint8Array | null;
  metadata: AviMetadata | null;
  compressionMode: number;   // 0 = zlib, 1 = zstd
  zstdLevel: number;         // 1–22, default 19
  gopSize: number;           // 0 = auto (255)
  audioCodec: TranscodeSettings["audioCodec"];
  flacLevel: number;
  opusBitrate: number;
  wasmReady: boolean;
  encoding: boolean;
  result: Uint8Array | null;
  /** Real-AVIF per-GOP contact sheet returned by the encode worker (Rust
   *  ravif — rendered inside the worker before the result is posted, the
   *  same grid an upload ships as `<stem>-thumbgrid.avif`). Offered for
   *  download on the result card. */
  thumbgridAvif: Blob | null;
  /** Blob URL of `thumbgridAvif` kept alive for the result-card preview
   *  (revoked on cleanup / re-render). */
  thumbgridPreviewUrl: string | null;
  fileName: string;
  worker: Worker | null;     // active encode worker
  encodeStartTime: number;
  memoryWarningDismissed: boolean;
}

let state: EncodeState = {
  aviBytes: null,
  metadata: null,
  compressionMode: 1,
  zstdLevel: 19,
  gopSize: 255,
  audioCodec: "flac",
  flacLevel: 5,
  opusBitrate: 128,
  wasmReady: false,
  encoding: false,
  result: null,
  thumbgridAvif: null,
  thumbgridPreviewUrl: null,
  fileName: "",
  worker: null,
  encodeStartTime: 0,
  memoryWarningDismissed: false,
};

// ── Settings sync ───────────────────────────────────────────────────────

/** Reflect the effective settings onto the settings controls. */
function syncSettingsControls(container: HTMLElement): void {
  const compToggle = container.querySelector("#comp-toggle");
  compToggle?.querySelectorAll(".toggle-btn").forEach((btn) => {
    const val = parseInt((btn as HTMLElement).dataset.value || "0", 10);
    (btn as HTMLElement).classList.toggle("active", val === state.compressionMode);
  });

  const zstdSlider = container.querySelector("#zstd-level") as HTMLInputElement | null;
  const zstdVal = container.querySelector("#zstd-level-val");
  if (zstdSlider) {
    zstdSlider.value = String(state.zstdLevel);
    zstdSlider.min = "1";
    zstdSlider.max = "22";
  }
  if (zstdVal) zstdVal.textContent = String(state.zstdLevel);

  const gopInput = container.querySelector("#gop-size") as HTMLInputElement | null;
  if (gopInput) gopInput.value = String(state.gopSize);
  const audioToggle = container.querySelector("#audio-toggle");
  audioToggle?.querySelectorAll(".toggle-btn").forEach((btn) => {
    (btn as HTMLElement).classList.toggle("active", (btn as HTMLElement).dataset.value === state.audioCodec);
  });
  const flacSlider = container.querySelector("#flac-level") as HTMLInputElement | null;
  const flacVal = container.querySelector("#flac-level-val");
  if (flacSlider) flacSlider.value = String(state.flacLevel);
  if (flacVal) flacVal.textContent = String(state.flacLevel);
  const opusSlider = container.querySelector("#opus-bitrate") as HTMLInputElement | null;
  const opusVal = container.querySelector("#opus-bitrate-val");
  if (opusSlider) opusSlider.value = String(state.opusBitrate);
  if (opusVal) opusVal.textContent = `${state.opusBitrate} kbps`;
  updateAudioQualityUI(container);
}

// ── Memory estimation ───────────────────────────────────────────────────

/** Estimate peak wasm heap usage for an encode operation, in bytes.
 *
 * Uses a worst-case 4 Bpp assumption (XRGB8888) so the estimate is
 * conservative — the actual usage for pal8 / rgb565 files will be lower.
 * The estimate covers:
 *   - Raw AVI bytes: `encode_avi` parses the file in place
 *     (`AviReader::open(Cursor::new(avi_bytes))`), so the whole thing is
 *     resident for the duration
 *   - Decoded raw frames for **one GOP**, worst-case 4 Bpp
 *   - The output `.zmbc`, which accumulates in the same wasm address space and
 *     is modelled at the input's size (recompressing ZMBV lands in that order
 *     of magnitude)
 *   - Overhead for encoder scratch and the audio chunk list (×1.2)
 *
 * The raw-frame term is deliberately **per GOP, not per file**: the encoder
 * allocates `gop_frames` at the GOP size and reuses it
 * (`zmbc-encoder-wasm/src/encoder.rs`), so it never holds every decoded frame.
 * Modelling it as `frameCount` — as this once did — overstated peak by orders
 * of magnitude on long captures and warned on files that encode comfortably.
 */
export function estimatePeakMemory(
  aviBytes: number,
  width: number,
  height: number,
  gopSize: number,
): number {
  // Decoded frames held at once: one GOP, in worst-case source format (4 Bpp).
  const rawFrames = Math.max(0, gopSize) * width * height * WORST_CASE_BPP;
  // Input stays resident, output accumulates alongside it.
  return Math.round((aviBytes * 2 + rawFrames) * MEM_OVERHEAD);
}

// ── Render ─────────────────────────────────────────────────────────────

export async function renderEncode(container: HTMLElement): Promise<void> {
  state.worker?.terminate();

  // Tear down listeners from a previous in-place render ("Encode another"
  // reuses this container) so window-level handlers don't accumulate.
  const prevCleanup = (container as any).__encodeCleanup;
  if (prevCleanup) prevCleanup();

  // Free the previous AviMetadata wasm wrapper before discarding state
  // (wasm-bindgen objects aren't garbage-collected by JS).
  state.metadata?.free();

  const settings = effectiveSettings();
  state = {
    aviBytes: null,
    metadata: null,
    compressionMode: compressionMode(settings.compression),
    zstdLevel: settings.zstdLevel,
    gopSize: settings.gopSize,
    audioCodec: settings.audioCodec,
    flacLevel: settings.flacLevel,
    opusBitrate: settings.opusBitrate,
    wasmReady: false,
    encoding: false,
    result: null,
    thumbgridAvif: null,
    thumbgridPreviewUrl: null,
    fileName: "",
    worker: null,
    encodeStartTime: 0,
    memoryWarningDismissed: false,
  };

  container.innerHTML = TEMPLATE;

  // Render auth button in header
  const authBtnContainer = document.getElementById("encode-auth-btn");
  if (authBtnContainer) {
    renderAuthButton(authBtnContainer);
  }

  // Sync the settings controls to the effective defaults (config can override
  // the baked-in code defaults), then apply forced-mode hiding.
  syncSettingsControls(container);
  if (hasForcedTranscodeSettings()) {
    const optionsEl = container.querySelector(".encode-settings-options");
    if (optionsEl) (optionsEl as HTMLElement).hidden = true;
    const noteEl = container.querySelector(".encode-settings-locked-note");
    if (noteEl) {
      (noteEl as HTMLElement).hidden = false;
      noteEl.textContent = `Settings locked by the operator: ${describeTranscodeSettings(settings)}`;
    }
  }

  container.querySelectorAll(".settings-section").forEach((el) => {
    const header = el.querySelector(".settings-section-header");
    const body = el.querySelector(".settings-section-body");
    if (header && body) {
      header.addEventListener("click", () => {
        el.classList.toggle("collapsed");
      });
    }
  });

  const statusEl = document.getElementById("encode-status")!;
  statusEl.textContent = "Loading encoder…";
  try {
    await init();
    state.wasmReady = true;
    statusEl.textContent = "Drop an AVI file to begin";
  } catch (e: any) {
    statusEl.textContent = `Failed to load encoder: ${e.message}`;
    return;
  }

  bindEvents(container);
  updateUI();
}

// ── Template ───────────────────────────────────────────────────────────

const TEMPLATE = `
<div class="encode-page">
  <header class="watch-header">
    <button id="encode-back" class="back-btn" aria-label="Back">←</button>
    <span class="logo-3d">lowres</span>
    <span class="watch-header-spacer" aria-hidden="true"></span>
    <div id="encode-auth-btn"></div>
    <div id="settings-slot"></div>
  </header>

  <div class="encode-content">
    <div class="encode-tagline">Encode demoscene captures — AVI to pixel-perfect .zmbc</div>

    <div class="drop-zone" id="drop-zone">
      <div class="drop-zone-content">
        <div class="drop-icon">
          <svg width="48" height="48" viewBox="0 0 48 48" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
            <path d="M24 34V14"/>
            <path d="M14 24l10-10 10 10"/>
            <path d="M10 38h28" stroke-width="2"/>
          </svg>
        </div>
        <p class="drop-text">Drop an AVI file here</p>
        <p class="drop-hint">or click to browse</p>
        <input type="file" id="file-input" accept=".avi" class="file-input"
               aria-label="Choose an AVI file to encode" />
      </div>
    </div>

    <div id="encode-status" class="encode-status">Initializing…</div>

    <div id="file-info" class="file-info" hidden>
      <div class="file-info-header">
        <span class="file-info-name" id="file-name"></span>
        <span class="file-info-badge" id="file-validity"></span>
      </div>
      <div class="file-info-grid" id="file-info-grid"></div>
    </div>

    <!-- Memory warning banner -->
    <div id="memory-warning" class="memory-warning" hidden>
      <div class="memory-warning-icon">⚠</div>
      <div class="memory-warning-body">
        <div class="memory-warning-title">High memory usage expected</div>
        <p class="memory-warning-text" id="memory-warning-text"></p>
        <button id="memory-warning-dismiss" class="memory-warning-dismiss">Encode anyway</button>
      </div>
    </div>

    <div id="settings-panel" class="settings-panel" hidden>
      <div class="encode-settings-options">
      <h2 class="panel-title">Settings</h2>

      <div class="settings-section">
        <div class="settings-section-header">
          <span class="settings-section-label">Compression</span>
          <span class="settings-section-arrow">▾</span>
        </div>
        <div class="settings-section-body">
          <div class="setting-row">
            <label class="setting-label">Codec</label>
            <div class="toggle-group" id="comp-toggle">
              <button class="toggle-btn" data-value="0">Zlib</button>
              <button class="toggle-btn active" data-value="1">Zstd</button>
            </div>
          </div>
          <div class="setting-row" id="zstd-level-row">
            <label class="setting-label" for="zstd-level">Zstd level</label>
            <div class="range-group">
              <input type="range" id="zstd-level" class="setting-range" min="1" max="22" value="19" />
              <span class="range-value" id="zstd-level-val">19</span>
            </div>
            <div class="range-hint">
              <span>1 (fast)</span>
              <span>22 (best)</span>
            </div>
          </div>
        </div>
      </div>

      <div class="settings-section">
        <div class="settings-section-header">
          <span class="settings-section-label">GOP Structure</span>
          <span class="settings-section-arrow">▾</span>
        </div>
        <div class="settings-section-body">
          <div class="setting-row">
            <label class="setting-label">Audio codec</label>
            <div class="toggle-group" id="audio-toggle">
              <button class="toggle-btn active" data-value="flac">FLAC</button>
              <button class="toggle-btn" data-value="opus">Opus</button>
            </div>
          </div>
          <div class="setting-row" id="flac-level-row">
            <label class="setting-label" for="flac-level">FLAC quality</label>
            <div class="range-group">
              <input type="range" id="flac-level" class="setting-range" min="0" max="8" value="5" />
              <span class="range-value" id="flac-level-val">5</span>
            </div>
            <p class="setting-note">Lossless at every level; higher uses more CPU for smaller files.</p>
          </div>
          <div class="setting-row" id="opus-bitrate-row" hidden>
            <label class="setting-label" for="opus-bitrate">Opus bitrate</label>
            <div class="range-group">
              <input type="range" id="opus-bitrate" class="setting-range" min="32" max="256" step="8" value="128" />
              <span class="range-value" id="opus-bitrate-val">128 kbps</span>
            </div>
          </div>
          <div class="setting-row">
            <label class="setting-label" for="gop-size">GOP size</label>
            <div class="input-group">
              <input type="number" id="gop-size" class="setting-input" min="0" max="4096" value="255" />
              <span class="input-suffix">frames</span>
            </div>
            <p class="setting-note">0 = auto (255). Larger = better compression, less seek granularity.</p>
          </div>
        </div>
      </div>
      </div>

      <p class="encode-settings-locked-note" hidden></p>

      <button id="encode-btn" class="encode-btn" disabled>
        <span class="encode-btn-icon">⚡</span>
        <span class="encode-btn-text">Encode to .zmbc</span>
      </button>
    </div>

    <div id="progress-section" class="progress-section" hidden>
      <div class="progress-bar-track">
        <div class="progress-bar-fill" id="progress-fill"></div>
      </div>
      <div class="progress-info">
        <span class="progress-text" id="progress-text">Starting…</span>
        <span class="progress-detail" id="progress-detail"></span>
      </div>
      <!-- Per-pass readouts, same split as the upload portal's transcode: the
           Opus pre-pass and the video pass run at rates that differ by orders
           of magnitude, so each gets its own bar. -->
      <div class="stream-progress" id="encode-stream-progress" hidden>
        <div class="stream-row" id="encode-stream-audio-row">
          <span class="stream-label" id="encode-stream-audio-label">Audio · Opus</span>
          <div class="stream-track">
            <div class="stream-fill stream-fill-audio" id="encode-stream-audio-fill"></div>
          </div>
          <span class="stream-pct" id="encode-stream-audio-pct">0%</span>
        </div>
        <div class="stream-row">
          <span class="stream-label" id="encode-stream-video-label">Video · ZMBV → zstd</span>
          <div class="stream-track">
            <div class="stream-fill" id="encode-stream-video-fill"></div>
          </div>
          <span class="stream-pct" id="encode-stream-video-pct">0%</span>
        </div>
      </div>
    </div>

    <div id="result-section" class="result-section" hidden>
      <div class="result-success">
        <div class="result-icon">✓</div>
        <div class="result-info">
          <span class="result-title">Encoding complete!</span>
          <span class="result-detail" id="result-detail"></span>
        </div>
      </div>

      <!-- Client-generated per-GOP thumbgrid (rendered inside the encode
           worker — the same real-AVIF contact sheet an upload would ship
           as <stem>-thumbgrid.avif). Hidden until the grid is ready. -->
      <div class="upload-thumbgrid-preview" id="encode-thumbgrid-preview" hidden>
        <div class="upload-thumbgrid-header">
          <span class="fw-semibold">🖼️ Thumbnails ready</span>
          <span class="upload-thumbgrid-caption" id="encode-thumbgrid-caption"></span>
        </div>
        <div class="upload-thumbgrid-scroll">
          <img id="encode-thumbgrid-img" class="upload-thumbgrid-img"
               alt="Per-GOP thumbnails generated during the encode" />
        </div>
      </div>

      <button id="download-btn" class="download-btn">
        <span class="download-icon">⬇</span>
        <span class="download-text">Download .zmbc</span>
      </button>
      <button id="download-thumbgrid-btn" class="download-btn-secondary" hidden>
        <span class="download-icon">⬇</span>
        <span class="download-text">Download thumbgrid .avif</span>
      </button>

      <button id="encode-another" class="encode-another-btn">Encode another file</button>
    </div>
    <div class="encode-hints">
      <span><kbd>Ctrl+E</kbd> Navigate to encode</span>
      <span><kbd>Esc</kbd> Cancel encoding</span>
    </div>
  </div>
</div>
`;

// ── Event binding ──────────────────────────────────────────────────────

function bindEvents(container: HTMLElement): void {
  const dropZone = document.getElementById("drop-zone")!;
  const fileInput = document.getElementById("file-input") as HTMLInputElement;
  const encodeBtn = document.getElementById("encode-btn") as HTMLButtonElement;
  const downloadBtn = document.getElementById("download-btn") as HTMLButtonElement;
  const downloadThumbgridBtn = document.getElementById(
    "download-thumbgrid-btn",
  ) as HTMLButtonElement;
  const encodeAnother = document.getElementById("encode-another") as HTMLButtonElement;
  const backBtn = document.getElementById("encode-back") as HTMLButtonElement;

  backBtn.addEventListener("click", () => navigate("/"));

  // ── Drop zone ──────────────────────────────────────────────────────
  setupDropZone(dropZone, {
    onDrop: (files) => {
      const file = files?.[0];
      if (file) handleFile(file);
    },
  });

  dropZone.addEventListener("click", () => fileInput.click());
  fileInput.addEventListener("change", () => {
    const file = fileInput.files?.[0];
    if (file) handleFile(file);
  });

  // ── Memory warning dismiss ─────────────────────────────────────────
  const dismissBtn = document.getElementById("memory-warning-dismiss") as HTMLButtonElement;
  dismissBtn.addEventListener("click", () => {
    state.memoryWarningDismissed = true;
    document.getElementById("memory-warning")!.hidden = true;
    updateUI();
  });

  // ── Compression toggle ─────────────────────────────────────────────
  const compToggle = document.getElementById("comp-toggle")!;
  compToggle.querySelectorAll(".toggle-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      compToggle.querySelectorAll(".toggle-btn").forEach((b) => b.classList.remove("active"));
      (btn as HTMLElement).classList.add("active");
      state.compressionMode = parseInt((btn as HTMLElement).dataset.value || "0", 10);
      updateUI();
    });
  });

  // ── Zstd level slider ──────────────────────────────────────────────
  const zstdSlider = document.getElementById("zstd-level") as HTMLInputElement;
  const zstdVal = document.getElementById("zstd-level-val")!;
  zstdSlider.addEventListener("input", () => {
    state.zstdLevel = parseInt(zstdSlider.value, 10);
    zstdVal.textContent = state.zstdLevel.toString();
  });

  // ── Audio codec + quality ─────────────────────────────────────────
  const audioToggle = document.getElementById("audio-toggle")!;
  audioToggle.querySelectorAll(".toggle-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      audioToggle.querySelectorAll(".toggle-btn").forEach((b) => b.classList.remove("active"));
      (btn as HTMLElement).classList.add("active");
      state.audioCodec = (btn as HTMLElement).dataset.value === "opus" ? "opus" : "flac";
      updateAudioQualityUI(container);
    });
  });
  const flacSlider = document.getElementById("flac-level") as HTMLInputElement;
  flacSlider.addEventListener("input", () => {
    state.flacLevel = parseInt(flacSlider.value, 10);
    document.getElementById("flac-level-val")!.textContent = String(state.flacLevel);
  });
  const opusSlider = document.getElementById("opus-bitrate") as HTMLInputElement;
  opusSlider.addEventListener("input", () => {
    state.opusBitrate = parseInt(opusSlider.value, 10);
    document.getElementById("opus-bitrate-val")!.textContent = `${state.opusBitrate} kbps`;
  });

  // ── GOP size ───────────────────────────────────────────────────────
  const gopInput = document.getElementById("gop-size") as HTMLInputElement;
  gopInput.addEventListener("input", () => {
    state.gopSize = parseInt(gopInput.value, 10) || 0;
  });

  // ── Encode button ──────────────────────────────────────────────────
  encodeBtn.addEventListener("click", () => startEncoding());

  // ── Download button ────────────────────────────────────────────────
  downloadBtn.addEventListener("click", () => {
    if (!state.result) return;
    const blob = new Blob([state.result as BlobPart], { type: "application/octet-stream" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    const baseName = state.fileName.replace(/\.avi$/i, "");
    a.href = url;
    a.download = `${baseName}.zmbc`;
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
    URL.revokeObjectURL(url);
  });

  // ── Download thumbgrid ────────────────────────────────────────────
  // The per-GOP AVIF contact sheet rendered inside the encode worker —
  // the same `<stem>-thumbgrid.avif` an upload would ship alongside the
  // .zmbc, so a download-only encode can carry its thumbnails too.
  downloadThumbgridBtn.addEventListener("click", () => {
    if (!state.thumbgridAvif) return;
    const url = URL.createObjectURL(state.thumbgridAvif);
    const a = document.createElement("a");
    const baseName = state.fileName.replace(/\.avi$/i, "");
    a.href = url;
    a.download = `${baseName}-thumbgrid.avif`;
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
    URL.revokeObjectURL(url);
  });

  // ── Encode another ─────────────────────────────────────────────────
  encodeAnother.addEventListener("click", () => {
    state.worker?.terminate();
    renderEncode(container);
  });

  // ── Keyboard shortcut: Escape cancels encoding ────────────────────
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === "Escape" && state.encoding) {
      e.preventDefault();
      cancelEncoding();
    }
  };
  window.addEventListener("keydown", onKeyDown);
  // Tear down the window listener when the view is torn down. main.ts invokes
  // `__encodeCleanup` on route change (mirroring `__uploadCleanup`), and
  // renderEncode invokes it before an in-place re-render.
  (container as any).__encodeCleanup = () => {
    window.removeEventListener("keydown", onKeyDown);
    // A route change can land mid-encode or after a probe: terminate the
    // in-flight worker and free the AviMetadata wasm wrapper (wasm-bindgen
    // objects aren't GC'd by JS). renderEncode's in-place re-render path
    // runs this via prevCleanup too.
    state.worker?.terminate();
    state.worker = null;
    state.metadata?.free();
    state.metadata = null;
    // Release the preview blob URL (re-render / route change).
    if (state.thumbgridPreviewUrl) URL.revokeObjectURL(state.thumbgridPreviewUrl);
    state.thumbgridPreviewUrl = null;
    state.thumbgridAvif = null;
  };
}

// ── Cancel encoding ────────────────────────────────────────────────────

function cancelEncoding(): void {
  if (!state.encoding) return;

  state.worker?.terminate();
  state.worker = null;
  state.encoding = false;

  const progressSection = document.getElementById("progress-section")!;
  const settingsPanel = document.getElementById("settings-panel")!;
  const resultSection = document.getElementById("result-section")!;
  const encodeBtn = document.getElementById("encode-btn") as HTMLButtonElement | null;

  progressSection.hidden = true;
  settingsPanel.hidden = false;
  resultSection.hidden = true;

  if (encodeBtn) encodeBtn.disabled = false;

  const statusEl = document.getElementById("encode-status")!;
  statusEl.textContent = "Encoding cancelled.";
}

// ── File handling ──────────────────────────────────────────────────────

function handleFile(file: File): void {
  const reader = new FileReader();
  const statusEl = document.getElementById("encode-status")!;
  statusEl.textContent = "Reading file…";

  reader.onload = async () => {
    const bytes = new Uint8Array(reader.result as ArrayBuffer);
    state.aviBytes = bytes;
    state.fileName = file.name;
    state.result = null;
    state.memoryWarningDismissed = false;

    if (!state.wasmReady) {
      statusEl.textContent = "Encoder not ready yet.";
      return;
    }

    state.metadata?.free();
    let meta: AviMetadata | null = null;
    try {
      meta = probe_avi_details(bytes) ?? null;
    } catch {
      // probe_avi_details throws on unparseable input (non-AVI garbage,
      // truncated files, etc.) — treat as null so the UI shows the
      // "Could not parse" error message below.
    }
    state.metadata = meta ?? null;

    if (!meta) {
      statusEl.textContent = "Could not parse this file as AVI.";
      updateFileInfo(null);
      return;
    }

    if (!meta.is_zmbv) {
      statusEl.textContent = "This AVI does not contain a ZMBV video stream.";
      updateFileInfo(meta);
      return;
    }

    statusEl.textContent = "Ready to encode";
    updateFileInfo(meta);
    checkMemoryWarning();
    updateUI();
  };

  reader.onerror = () => {
    document.getElementById("encode-status")!.textContent = "Failed to read file.";
  };

  reader.readAsArrayBuffer(file);
}

// ── Memory warning ─────────────────────────────────────────────────────

function checkMemoryWarning(): void {
  const meta = state.metadata;
  if (!meta || !state.aviBytes) return;

  // `gopSize` 0 means auto — the encoder's default, mirrored by CODE_DEFAULTS.
  const gopSize = state.gopSize || CODE_DEFAULTS.gopSize;
  const estimate = estimatePeakMemory(state.aviBytes.length, meta.width, meta.height, gopSize);
  const warningEl = document.getElementById("memory-warning")!;
  const textEl = document.getElementById("memory-warning-text")!;

  if (estimate < MEM_WARN_THRESHOLD || state.memoryWarningDismissed) {
    warningEl.hidden = true;
    return;
  }

  const isDanger = estimate >= MEM_DANGER_THRESHOLD;
  warningEl.className = isDanger ? "memory-warning danger" : "memory-warning";
  warningEl.hidden = false;

  const estimated = formatSize(estimate);
  const safe = formatSize(MEM_WARN_THRESHOLD);
  textEl.innerHTML =
    `This encode may use up to <strong>${estimated}</strong> of wasm heap ` +
    `memory (recommended limit: ${safe}). ` +
    (isDanger
      ? "Your browser may crash or become unresponsive. Proceed only if you have sufficient memory."
      : "Consider encoding shorter segments if you experience performance issues.");
}

// ── UI updates ─────────────────────────────────────────────────────────

function updateFileInfo(meta: AviMetadata | null): void {
  const panel = document.getElementById("file-info")!;
  const nameEl = document.getElementById("file-name")!;
  const validityEl = document.getElementById("file-validity")!;
  const grid = document.getElementById("file-info-grid")!;

  if (!meta) {
    panel.hidden = true;
    return;
  }

  panel.hidden = false;
  nameEl.textContent = state.fileName;

  if (meta.is_zmbv) {
    validityEl.textContent = "✓ ZMBV";
    validityEl.className = "file-info-badge valid";
  } else {
    validityEl.textContent = "✗ Not ZMBV";
    validityEl.className = "file-info-badge invalid";
  }

  const fps = meta.fps_num / meta.fps_den;
  const duration = meta.frame_count / fps;
  const mins = Math.floor(duration / 60);
  const secs = Math.floor(duration % 60);

  const rows: { label: string; value: string }[] = [
    { label: "Resolution", value: `${meta.width} × ${meta.height}` },
    { label: "Frames", value: meta.frame_count.toLocaleString() },
    { label: "Framerate", value: `${meta.fps_num}/${meta.fps_den} (${fps.toFixed(4)} fps)` },
    { label: "Duration", value: `${mins}:${secs.toString().padStart(2, "0")}` },
  ];

  if (meta.has_audio) {
    const codecName = meta.audio_bits_per_sample > 0
      ? `PCM ${meta.audio_bits_per_sample}-bit`
      : "PCM";
    const freq = meta.audio_sample_rate >= 1000
      ? `${(meta.audio_sample_rate / 1000).toFixed(1)} kHz`
      : `${meta.audio_sample_rate} Hz`;
    const chLabel = meta.audio_channels === 1 ? "Mono" : meta.audio_channels === 2 ? "Stereo" : `${meta.audio_channels} ch`;
    rows.push({
      label: "Audio",
      value: `${codecName} · ${chLabel} · ${freq}`,
    });
  } else {
    rows.push({ label: "Audio", value: "No audio stream" });
  }

  grid.innerHTML = rows
    .map(
      (r) => `
      <div class="info-cell">
        <span class="info-label">${r.label}</span>
        <span class="info-value">${r.value}</span>
      </div>
    `
    )
    .join("");
}

function updateUI(): void {
  const settingsPanel = document.getElementById("settings-panel")!;
  const encodeBtn = document.getElementById("encode-btn") as HTMLButtonElement;
  const zstdRow = document.getElementById("zstd-level-row")!;

  const hasValidFile = state.metadata !== null && state.metadata.is_zmbv;

  settingsPanel.hidden = !hasValidFile;
  // Don't block the encode button based on the memory warning — the
  // warning banner (shown in checkMemoryWarning) is informational and
  // the user can make their own risk assessment.
  encodeBtn.disabled = !hasValidFile || !state.wasmReady || state.encoding;

  zstdRow.style.display = state.compressionMode === 1 ? "flex" : "none";
}

function updateAudioQualityUI(root: ParentNode): void {
  const flacRow = root.querySelector("#flac-level-row") as HTMLElement | null;
  const opusRow = root.querySelector("#opus-bitrate-row") as HTMLElement | null;
  const isOpus = state.audioCodec === "opus";
  if (flacRow) flacRow.hidden = isOpus;
  if (opusRow) opusRow.hidden = !isOpus;
}

// ── Encoding (Web Worker) ──────────────────────────────────────────────

function startEncoding(): void {
  if (!state.aviBytes || state.encoding) return;
  state.encoding = true;
  state.encodeStartTime = performance.now();

  const settingsPanel = document.getElementById("settings-panel")!;
  const progressSection = document.getElementById("progress-section")!;
  const resultSection = document.getElementById("result-section")!;
  const progressFill = document.getElementById("progress-fill")!;
  const progressText = document.getElementById("progress-text")!;
  const progressDetail = document.getElementById("progress-detail")!;
  const encodeBtn = document.getElementById("encode-btn") as HTMLButtonElement;
  encodeBtn.disabled = true;

  settingsPanel.hidden = true;
  resultSection.hidden = true;
  progressSection.hidden = false;

  progressFill.classList.add("progress-indeterminate");
  progressFill.style.width = "30%";
  progressText.textContent = "Initializing worker…";

  const meta = state.metadata!;
  // A silent AVI has no audio frames for `AudioEncoder`: the codec setting says
  // how existing audio is written, not whether audio exists (same guard as the
  // portal's transcode — a forced Opus setting used to fail these outright).
  const hasAudio = meta.audio_channels > 0 && meta.audio_sample_rate > 0;
  const streamCodes = {
    audioCodec: hasAudio ? state.audioCodec : ("none" as const),
    compression: state.compressionMode === 1 ? ("zstd" as const) : ("zlib" as const),
  };
  paintStreamProgress("encode-stream", initialStreamView(streamCodes));

  const frames = meta.frame_count;
  const fps = meta.fps_num / meta.fps_den;
  const seconds = frames / fps;
  progressDetail.textContent = `${frames.toLocaleString()} frames · ${seconds.toFixed(1)}s · ${meta.width}×${meta.height}`;

  const worker = new Worker(
    new URL("./encode-worker.ts", import.meta.url),
    { type: "module" },
  );
  state.worker = worker;

  worker.onmessage = (e) => {
    const msg = e.data;
    switch (msg.type) {
      case "progress":
        progressFill.classList.remove("progress-indeterminate");
        // Floor the first ticks to mitigate the jump from the indeterminate
        // pulse (which animates ~10–60%) down to the very early per-GOP
        // ticks (1–5%). The CSS width transition smooths the remaining
        // shrink — purely cosmetic.
        const pct = Math.max(5, Math.round(msg.progress * 100));
        progressFill.style.width = `${pct}%`;
        const streams = streamProgressFor(msg as EncodeProgressMessage, streamCodes);
        paintStreamProgress("encode-stream", streams);
        progressText.textContent = `${streams.text} ${pct}%`;
        break;

      case "result":
        finishEncoding(
          msg.zmbcBytes as Uint8Array,
          msg.thumbgridBytes as Uint8Array | null,
        );
        cleanupWorker();
        break;

      case "error":
        failEncoding(msg.message);
        cleanupWorker();
        break;
    }
  };

  worker.onerror = (err) => {
    failEncoding(err.message || "Worker error");
    cleanupWorker();
  };

  progressText.textContent = "Encoding…";

  worker.postMessage({
    type: "encode",
    aviBytes: state.aviBytes,
    compressionMode: state.compressionMode,
    zstdLevel: state.zstdLevel,
    gopSize: state.gopSize,
    audioCodec: hasAudio ? audioCodecMode(state.audioCodec) : 0,
    flacLevel: state.flacLevel,
    opusBitrate: state.opusBitrate,
  });
}

// ── Encoding lifecycle helpers ─────────────────────────────────────────

function cleanupWorker(): void {
  if (state.worker) {
    state.worker.terminate();
    state.worker = null;
  }
  state.encoding = false;
  const encodeBtn = document.getElementById("encode-btn") as HTMLButtonElement | null;
  if (encodeBtn) encodeBtn.disabled = false;
}

function finishEncoding(result: Uint8Array, thumbgridBytes?: Uint8Array | null): void {
  state.result = result;
  // The encode worker rendered the per-GOP AVIF contact sheet (Rust ravif,
  // the same real-AVIF grid an upload ships as <stem>-thumbgrid.avif)
  // before posting the result — keep it for the preview + download.
  if (thumbgridBytes && thumbgridBytes.length > 0) {
    state.thumbgridAvif = new Blob([thumbgridBytes as BlobPart], { type: "image/avif" });
  }
  const elapsed = ((performance.now() - state.encodeStartTime) / 1000).toFixed(1);

  const progressFill = document.getElementById("progress-fill")!;
  const progressSection = document.getElementById("progress-section")!;
  const resultSection = document.getElementById("result-section")!;

  progressFill.classList.remove("progress-indeterminate");
  progressFill.style.width = "100%";
  // Both passes are finished: the readouts have said everything they can.
  hideStreamProgress("encode-stream");

  setTimeout(() => {
    progressSection.hidden = true;
    resultSection.hidden = false;

    const resultDetail = document.getElementById("result-detail")!;
    const resultSize = formatSize(result.length);
    const ratio =
      result.length > 0 && state.aviBytes!.length > 0
        ? ((1 - result.length / state.aviBytes!.length) * 100).toFixed(1)
        : "0.0";

    const meta = state.metadata!;
    resultDetail.textContent = `${resultSize} (${ratio}% smaller) · ${elapsed}s · ${meta.width}×${meta.height}`;

    const statusEl = document.getElementById("encode-status")!;
    statusEl.textContent = `Encoded in ${elapsed}s — ${resultSize} (saved ${ratio}%)`;

    // Show the client-generated thumbgrid preview + download. The caption
    // mirrors the fixed server geometry from the header's gop_count — here
    // derived from the AVI probe + the GOP size the encode actually used
    // (stride = ceil(gop/64)), matching the upload page's caption.
    const gridBlob = state.thumbgridAvif;
    const preview = document.getElementById("encode-thumbgrid-preview");
    const previewImg = document.getElementById("encode-thumbgrid-img") as HTMLImageElement | null;
    const previewCaption = document.getElementById("encode-thumbgrid-caption");
    const downloadThumbgridBtn = document.getElementById(
      "download-thumbgrid-btn",
    ) as HTMLButtonElement | null;
    if (preview && previewImg && gridBlob) {
      const gopSize = state.gopSize || 255;
      const gopCount = Math.ceil(meta.frame_count / gopSize);
      const stride = gopCount > 64 ? Math.ceil(gopCount / 64) : 1;
      const thumbCount = Math.ceil(gopCount / stride);
      state.thumbgridPreviewUrl = URL.createObjectURL(gridBlob);
      previewImg.src = state.thumbgridPreviewUrl;
      if (previewCaption) {
        const strideNote = stride > 1 ? ` · every ${stride}th GOP` : "";
        previewCaption.textContent =
          `${thumbCount} GOP thumbnail${thumbCount === 1 ? "" : "s"}${strideNote}`;
      }
      preview.hidden = false;
    }
    if (downloadThumbgridBtn) {
      downloadThumbgridBtn.hidden = !gridBlob;
    }
  }, 400);
}

function failEncoding(message: string): void {
  const progressSection = document.getElementById("progress-section")!;
  const settingsPanel = document.getElementById("settings-panel")!;

  hideStreamProgress("encode-stream");
  progressSection.hidden = true;
  settingsPanel.hidden = false;

  const statusEl = document.getElementById("encode-status")!;
  statusEl.textContent = `Encoding failed: ${message}`;
}

// ── Helpers ────────────────────────────────────────────────────────────
// (formatSize moved to zmbc-web-player-shared/dom-helpers.ts)
