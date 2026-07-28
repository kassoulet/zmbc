/**
 * Encode view — AVI-to-ZMBC encoder with drag-drop, settings, progress, and download.
 *
 * Uses a Web Worker to run `encode_avi()` off the main thread so the UI stays
 * responsive during long encodes on large files.
 */

import init, {
  probe_avi_details,
  type AviMetadata,
} from "zmbc-web-encoder";
import { navigate } from "./router";
import { addVideo, type StoredVideo } from "./storage";

// ── Constants ──────────────────────────────────────────────────────────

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
  gopSize: number;           // 0 = auto (256)
  wasmReady: boolean;
  encoding: boolean;
  result: Uint8Array | null;
  fileName: string;
  worker: Worker | null;     // active encode worker
  encodeStartTime: number;
  memoryWarningDismissed: boolean;
  savedToCollection: boolean;
}

let state: EncodeState = {
  aviBytes: null,
  metadata: null,
  compressionMode: 1,
  zstdLevel: 19,
  gopSize: 256,
  wasmReady: false,
  encoding: false,
  result: null,
  fileName: "",
  worker: null,
  encodeStartTime: 0,
  memoryWarningDismissed: false,
  savedToCollection: false,
};

// ── Memory estimation ───────────────────────────────────────────────────

/** Estimate peak wasm heap usage for an encode operation, in bytes.
 *
 * Uses a worst-case 4 Bpp assumption (XRGB8888) so the estimate is
 * conservative — the actual usage for pal8 / rgb565 files will be lower.
 * The estimate covers:
 *   - Raw AVI bytes (the full file buffer)
 *   - Decoded raw frames (all frames in source format, worst-case 4 Bpp)
 *   - Overhead for encoder scratch, audio ring, output buffer (×1.2)
 */
export function estimatePeakMemory(
  aviBytes: number,
  width: number,
  height: number,
  frameCount: number,
): number {
  // Raw decoded frames in worst-case source format (4 Bpp).
  const rawFrames = frameCount * width * height * WORST_CASE_BPP;
  // Total: AVI bytes + raw frames, with overhead.
  return Math.round((aviBytes + rawFrames) * MEM_OVERHEAD);
}

// ── Render ─────────────────────────────────────────────────────────────

export async function renderEncode(container: HTMLElement): Promise<void> {
  state.worker?.terminate();

  state = {
    aviBytes: null,
    metadata: null,
    compressionMode: 1,
    zstdLevel: 19,
    gopSize: 256,
    wasmReady: false,
    encoding: false,
    result: null,
    fileName: "",
    worker: null,
    encodeStartTime: 0,
    memoryWarningDismissed: false,
    savedToCollection: false,
  };

  container.innerHTML = TEMPLATE;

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
    <button id="encode-back" class="back-btn">← Back</button>
    <span class="watch-title">ZMBC Encoder</span>
  </header>

  <div class="encode-content">
    <div class="encode-tagline">Convert AVI captures to compressed .zmbc</div>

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
            <label class="setting-label" for="gop-size">GOP size</label>
            <div class="input-group">
              <input type="number" id="gop-size" class="setting-input" min="0" max="4096" value="256" />
              <span class="input-suffix">frames</span>
            </div>
            <p class="setting-note">0 = auto (256). Larger = better compression, less seek granularity.</p>
          </div>
        </div>
      </div>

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
    </div>

    <div id="result-section" class="result-section" hidden>
      <div class="result-success">
        <div class="result-icon">✓</div>
        <div class="result-info">
          <span class="result-title">Encoding complete!</span>
          <span class="result-detail" id="result-detail"></span>
        </div>
      </div>
      <button id="download-btn" class="download-btn">
        <span class="download-icon">⬇</span>
        <span class="download-text">Download .zmbc</span>
      </button>
      <button id="save-to-collection-btn" class="save-to-collection-btn">
        <span class="download-icon">💾</span>
        <span class="download-text">Save to Collection</span>
      </button>
      <div id="save-status" class="save-status" hidden></div>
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
  const saveBtn = document.getElementById("save-to-collection-btn") as HTMLButtonElement;
  const encodeAnother = document.getElementById("encode-another") as HTMLButtonElement;
  const backBtn = document.getElementById("encode-back") as HTMLButtonElement;

  backBtn.addEventListener("click", () => navigate("/"));

  // ── Drop zone ──────────────────────────────────────────────────────
  let dragDepth = 0;

  dropZone.addEventListener("dragenter", (e) => {
    e.preventDefault();
    dragDepth++;
    dropZone.classList.add("drag-active");
  });

  dropZone.addEventListener("dragover", (e) => e.preventDefault());

  dropZone.addEventListener("dragleave", () => {
    dragDepth--;
    if (dragDepth <= 0) {
      dragDepth = 0;
      dropZone.classList.remove("drag-active");
    }
  });

  dropZone.addEventListener("drop", (e) => {
    e.preventDefault();
    dragDepth = 0;
    dropZone.classList.remove("drag-active");
    const file = e.dataTransfer?.files?.[0];
    if (file) handleFile(file);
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

  // ── Save to collection ────────────────────────────────────────────
  saveBtn.addEventListener("click", () => saveToCollection());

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
  // Clean up the listener when the view is torn down.
  // Use MutationObserver or rely on router's innerHTML replacement.
  // Since encode.ts doesn't have a teardown hook, we store the handler
  // on the container so it can be removed if needed.
  (container as any)._encodeKeydown = onKeyDown;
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

  const estimate = estimatePeakMemory(state.aviBytes.length, meta.width, meta.height, meta.frame_count);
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
        const pct = Math.round(msg.progress * 100);
        progressFill.style.width = `${pct}%`;
        progressText.textContent = `Encoding… ${pct}%`;
        break;

      case "result":
        finishEncoding(msg.zmbcBytes as Uint8Array);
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

function finishEncoding(result: Uint8Array): void {
  state.result = result;
  const elapsed = ((performance.now() - state.encodeStartTime) / 1000).toFixed(1);

  const progressFill = document.getElementById("progress-fill")!;
  const progressSection = document.getElementById("progress-section")!;
  const resultSection = document.getElementById("result-section")!;

  progressFill.classList.remove("progress-indeterminate");
  progressFill.style.width = "100%";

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

    // Reset save-to-collection state for this new result.
    state.savedToCollection = false;
    updateSaveButton();
  }, 400);
}

function failEncoding(message: string): void {
  const progressSection = document.getElementById("progress-section")!;
  const settingsPanel = document.getElementById("settings-panel")!;

  progressSection.hidden = true;
  settingsPanel.hidden = false;

  const statusEl = document.getElementById("encode-status")!;
  statusEl.textContent = `Encoding failed: ${message}`;
}

// ── Save to collection ─────────────────────────────────────────────────

/** Build the `addVideo` payload from encoder state — pure, no DOM or side
 *  effects.  Exported so the metadata-extraction logic can be unit-tested
 *  independently of the full save-to-collection UI flow. */
export function buildSavePayload(
  metadata: AviMetadata,
  fileName: string,
  result: Uint8Array,
  compressionMode: number,
): Omit<StoredVideo, "id" | "addedAt"> {
  const baseName = fileName.replace(/\.avi$/i, "");
  return {
    title: baseName,
    description: "",
    tags: [],
    zmbcBlob: new Blob([result as BlobPart], { type: "application/octet-stream" }),
    thumbnailBlob: null,
    thumbnailMime: "",
    fileSize: result.length,
    width: metadata.width,
    height: metadata.height,
    frameCount: metadata.frame_count,
    framerateNum: metadata.fps_num,
    framerateDen: metadata.fps_den,
    pixelFormat: 0x20, // XRGB8888 — the output format of the encoder
    compression: compressionMode === 0 ? 0 : 1, // 0=zlib, 1=zstd
    audioCodec: metadata.has_audio ? 1 : 0, // 1=FLAC, 0=none
    visibility: "public",
  };
}

/** Exported for testing — allows test code to manipulate the module-level
 *  state before calling [`saveToCollection`]. */
export function __setEncodeStateForTest(patch: Partial<EncodeState>): void {
  Object.assign(state, patch);
}

/** Exported for testing — returns the current `savedToCollection` flag
 *  so tests can verify the post-save state transition without exposing
 *  the full `state` object. */
export function __getSavedToCollectionForTest(): boolean {
  return state.savedToCollection;
}

/** Save the current encode result to the local IndexedDB collection.
 *  Exported for testing — called by the "Save to Collection" button
 *  click handler in [`bindEvents`]. */
export async function saveToCollection(): Promise<void> {
  if (!state.result || state.savedToCollection) return;

  const saveBtn = document.getElementById("save-to-collection-btn") as HTMLButtonElement;
  const saveStatus = document.getElementById("save-status")!;
  saveBtn.disabled = true;
  saveBtn.querySelector(".download-text")!.textContent = "Saving…";

  try {
    const payload = buildSavePayload(
      state.metadata!,
      state.fileName,
      state.result,
      state.compressionMode,
    );

    await addVideo(payload);

    state.savedToCollection = true;
    saveStatus.hidden = false;
    saveStatus.textContent = `✓ Saved "${payload.title}" to your collection.`;
    saveStatus.className = "save-status success";
    updateSaveButton();
  } catch (err: any) {
    saveStatus.hidden = false;
    saveStatus.textContent = `Failed to save: ${err.message || "Unknown error"}`;
    saveStatus.className = "save-status error";
    saveBtn.disabled = false;
    saveBtn.querySelector(".download-text")!.textContent = "Save to Collection";
  }
}

function updateSaveButton(): void {
  const saveBtn = document.getElementById("save-to-collection-btn") as HTMLButtonElement | null;
  if (!saveBtn) return;
  if (state.savedToCollection) {
    saveBtn.disabled = true;
    saveBtn.querySelector(".download-text")!.textContent = "Saved ✓";
    saveBtn.classList.add("saved");
  } else {
    saveBtn.disabled = false;
    saveBtn.querySelector(".download-text")!.textContent = "Save to Collection";
    saveBtn.classList.remove("saved");
  }
}

// ── Helpers ────────────────────────────────────────────────────────────

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}
