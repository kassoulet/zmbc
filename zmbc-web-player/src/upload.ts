/**
 * Upload view — drag-and-drop .zmbc upload portal with progress and presigned POST.
 *
 * Route: `#/upload`
 *
 * Uploads .zmbc files to an S3-compatible object store via presigned POST
 * when a server endpoint is configured, or falls back to the local
 * IndexedDB collection.
 *
 * Config (set before page load):
 *   window.ZMBC_S3_UPLOAD_URL    — presigned POST endpoint
 *   window.ZMBC_S3_UPLOAD_BUCKET — bucket name for display
 *   window.ZMBC_CDN_BASE_URL     — CDN base URL for watch/studio links
 */

import { TIMEOUT_S3_PRESIGNED } from "zmbc-web-player-shared/timeouts";
import { Decoder, HeaderInfo } from "zmbc-web-player-shared/decoder";
import { formatSize, setupDropZone } from "zmbc-web-player-shared/dom-helpers";
import { navigate } from "./router";
import { addVideo } from "./storage";
import { escapeHtml } from "zmbc-web-player-shared/dom";
import { pixelFormatLabel, audioLabel } from "zmbc-web-player-shared/format-helpers";
import encoderInit, { probe_avi_details, type AviMetadata } from "zmbc-web-encoder";

// ── Types ──────────────────────────────────────────────────────────────

interface UploadState {
  file: File | null;
  bytes: Uint8Array | null;
  fileType: "zmbc" | "avi" | null;
  header: HeaderInfo | null;
  frameCount: number;
  uploading: boolean;
  progress: number;          // 0–1
  uploadMode: "s3" | "local";
  result: "idle" | "done" | "error";
  resultMessage: string;
  savedVideoId: string | null;
  /** CDN/media URL for S3 uploads — used to redirect to studio after upload. */
  mediaUrl: string | null;
  // ── AVI transcode state ──
  aviMeta: AviMetadata | null;
  encoding: boolean;
  encodeProgress: number;
  encodedZmbcBytes: Uint8Array | null;
  worker: Worker | null;
  compressionMode: number;
  zstdLevel: number;
  gopSize: number;
  encoderWasmReady: boolean;
}

declare global {
  interface Window {
    ZMBC_S3_UPLOAD_URL?: string;
    ZMBC_S3_UPLOAD_BUCKET?: string;
    ZMBC_CDN_BASE_URL?: string;
  }
}

// ── State ──────────────────────────────────────────────────────────────

const DEFAULT_STATE: UploadState = {
  file: null,
  bytes: null,
  fileType: null,
  header: null,
  frameCount: 0,
  uploading: false,
  progress: 0,
  uploadMode: window.ZMBC_S3_UPLOAD_URL ? "s3" : "local",
  result: "idle",
  resultMessage: "",
  savedVideoId: null,
  mediaUrl: null,
  aviMeta: null,
  encoding: false,
  encodeProgress: 0,
  encodedZmbcBytes: null,
  worker: null,
  compressionMode: 1,
  zstdLevel: 19,
  gopSize: 256,
  encoderWasmReady: false,
};

let state: UploadState = { ...DEFAULT_STATE };

// ── Render ─────────────────────────────────────────────────────────────

export async function renderUpload(container: HTMLElement): Promise<void> {
  // Terminate any previous worker
  state.worker?.terminate();
  state = { ...DEFAULT_STATE };
  container.innerHTML = TEMPLATE;

  // Register cleanup so main.ts can terminate worker and free WASM on route change
  (container as any).__uploadCleanup = () => {
    state.worker?.terminate();
    state.worker = null;
    state.encoding = false;
    if ((container as any).__uploadAbort) {
      (container as any).__uploadAbort.abort();
    }
  };

  // Initialise encoder WASM for AVI probing
  const statusEl = document.getElementById("upload-status")!;
  try {
    await encoderInit();
    state.encoderWasmReady = true;
  } catch {
    // Encoder WASM not available — AVI transcode disabled but .zmbc upload still works
  }

  // Back button
  document.getElementById("upload-back")!.addEventListener("click", () => {
    navigate("/");
  });

  // Mode toggle
  bindModeToggle();

  // Drop zone
  const dropZone = document.getElementById("upload-drop-zone")!;
  const fileInput = document.getElementById("upload-file-input") as HTMLInputElement;

  setupDropZone(dropZone, {
    onDrop: (files) => {
      const file = files?.[0];
      if (file) handleFile(file);
    },
  });

  dropZone.addEventListener("click", () => {
    if (!state.uploading && !state.encoding) fileInput.click();
  });

  fileInput.addEventListener("change", () => {
    const file = fileInput.files?.[0];
    if (file) handleFile(file);
  });

  // Upload button (for .zmbc files)
  document.getElementById("upload-start-btn")!.addEventListener("click", startUpload);

  // Transcode button (for .avi files)
  document.getElementById("upload-transcode-btn")!.addEventListener("click", startAviTranscode);

  // Compression toggle
  const compToggle = document.getElementById("upload-comp-toggle")!;
  compToggle.querySelectorAll(".toggle-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      compToggle.querySelectorAll(".toggle-btn").forEach((b) => b.classList.remove("active"));
      (btn as HTMLElement).classList.add("active");
      state.compressionMode = parseInt((btn as HTMLElement).dataset.value || "0", 10);
      updateCompressionUI();
    });
  });

  // Zstd level slider
  const zstdSlider = document.getElementById("upload-zstd-level") as HTMLInputElement;
  const zstdVal = document.getElementById("upload-zstd-level-val")!;
  zstdSlider.addEventListener("input", () => {
    state.zstdLevel = parseInt(zstdSlider.value, 10);
    zstdVal.textContent = state.zstdLevel.toString();
  });

  // GOP size
  const gopInput = document.getElementById("upload-gop-size") as HTMLInputElement;
  gopInput.addEventListener("input", () => {
    state.gopSize = parseInt(gopInput.value, 10) || 0;
  });

  // Retry
  document.getElementById("upload-retry-btn")!.addEventListener("click", () => {
    state.result = "idle";
    updateUI();
  });

  // Change file buttons    // Store AbortController for route-change safety (accessible from module-level functions)
    const abortController = new AbortController();
    (container as any).__uploadAbort = abortController;

    const resetToIdle = () => {
      abortController.abort();
      state.worker?.terminate();
    state.worker = null;
    state.file = null;
    state.bytes = null;
    state.header = null;
    state.aviMeta = null;
    state.encodedZmbcBytes = null;
    state.encoding = false;
    state.encodeProgress = 0;
    state.result = "idle";
    state.progress = 0;
    state.savedVideoId = null;
    state.mediaUrl = null;
    updateUI();
    statusEl.textContent = "Drop a .zmbc or .avi file to begin";
    document.getElementById("upload-progress-section")!.hidden = true;
    document.getElementById("upload-result-section")!.hidden = true;
    document.getElementById("upload-mode-section")!.classList.remove("dimmed");
  };

  document.getElementById("upload-change-btn")!.addEventListener("click", resetToIdle);
  document.getElementById("upload-change-btn-2")?.addEventListener("click", resetToIdle);

  // Open actions
  document.getElementById("upload-open-watch")!.addEventListener("click", () => {
    const url = state.mediaUrl || (state.savedVideoId ? `local:${state.savedVideoId}` : null);
    if (url) navigate(`/watch?url=${encodeURIComponent(url)}`);
  });
  document.getElementById("upload-open-studio")!.addEventListener("click", () => {
    const url = state.mediaUrl || (state.savedVideoId ? `local:${state.savedVideoId}` : null);
    if (url) {
      navigate(`/studio?url=${encodeURIComponent(url)}`);
    } else if (state.file) {
      navigate(`/studio?url=${encodeURIComponent("/zmbc-tv/" + state.file.name)}`);
    }
  });
  document.getElementById("upload-open-browse")!.addEventListener("click", () => {
    navigate("/");
  });

  // Show a notice if encoder WASM isn't available
  if (!state.encoderWasmReady) {
    const encoderNotice = document.createElement("div");
    encoderNotice.className = "upload-mode-note upload-mode-warning";
    encoderNotice.style.margin = "12px 0 0";
    encoderNotice.innerHTML =
      "⚠ AVI-to-ZMBC transcoding is not available (encoder WASM not loaded). " +
      "You can still upload .zmbc files.";
    document.getElementById("upload-mode-section")!.after(encoderNotice);
  }

  statusEl.textContent = "Drop a .zmbc or .avi file to begin";
}

// ── Template ───────────────────────────────────────────────────────────

const TEMPLATE = `
<div class="upload-page">
  <header class="watch-header">
    <button id="upload-back" class="back-btn">← Back</button>
    <span class="logo-3d">ZMBC</span>
    <span class="logo-sub">zmbc.stream</span>
    <span class="watch-title">Upload Portal</span>
    <a href="#/about" class="nav-link" style="margin-left:auto">ℹ️ About</a>
  </header>

  <div class="upload-content">
    <div class="upload-tagline">
      Upload your .zmbc captures — or .avi files to transcode — to the media server or save them locally.
    </div>

    <!-- ── Drop Zone ── -->
    <div class="upload-drop-zone" id="upload-drop-zone">
      <div class="upload-drop-content">
        <div class="upload-drop-icon">
          <svg width="48" height="48" viewBox="0 0 48 48" fill="none" stroke="currentColor"
               stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
            <path d="M24 34V14"/>
            <path d="M14 24l10-10 10 10"/>
            <path d="M10 38h28" stroke-width="2"/>
          </svg>
        </div>
        <p class="upload-drop-text">Drop a .zmbc or .avi file here</p>
        <p class="upload-drop-hint">or click to browse</p>
        <input type="file" id="upload-file-input" accept=".zmbc,.avi" class="file-input"
               aria-label="Choose a .zmbc or .avi file to upload" />
      </div>
    </div>

    <div id="upload-status" class="upload-status">Ready</div>

    <!-- ── Settings Panel (AVI transcode) ── -->
    <div id="upload-avi-settings" class="upload-avi-settings" hidden>
      <h3 class="upload-settings-title">Transcode Settings</h3>
      <div class="setting-row">
        <label class="setting-label">Compression</label>
        <div class="toggle-group" id="upload-comp-toggle">
          <button class="toggle-btn" data-value="0">Zlib</button>
          <button class="toggle-btn active" data-value="1">Zstd</button>
        </div>
      </div>
      <div class="setting-row" id="upload-zstd-level-row">
        <label class="setting-label" for="upload-zstd-level">Zstd level</label>
        <div class="range-group">
          <input type="range" id="upload-zstd-level" class="setting-range" min="1" max="22" value="19" />
          <span class="range-value" id="upload-zstd-level-val">19</span>
        </div>
      </div>
      <div class="setting-row">
        <label class="setting-label" for="upload-gop-size">GOP size</label>
        <div class="input-group">
          <input type="number" id="upload-gop-size" class="setting-input" min="1" max="4096" value="256" />
          <span class="input-suffix">frames</span>
        </div>
      </div>
    </div>

    <!-- ── Mode Toggle ── -->
    <div id="upload-mode-section" class="upload-mode-section">
      <div class="upload-mode-toggle">
        <span class="upload-mode-label">Upload to</span>
        <button id="upload-mode-s3" class="upload-mode-btn active" data-mode="s3">
          ☁ S3 / Media Server
        </button>
        <button id="upload-mode-local" class="upload-mode-btn" data-mode="local">
          💾 Local Collection
        </button>
      </div>
      <p id="upload-mode-note" class="upload-mode-note">
        Uploads to your S3-compatible media storage. Configure via
        <code>ZMBC_S3_UPLOAD_URL</code>.
      </p>
    </div>

    <!-- ── File Info ── -->
    <div id="upload-file-info" class="upload-file-info" hidden>
      <div class="upload-file-info-header">
        <span class="upload-file-info-name" id="upload-file-name"></span>
        <span class="upload-file-info-size" id="upload-file-size"></span>
      </div>
      <div class="upload-file-info-grid" id="upload-file-info-grid"></div>
      <div id="upload-actions" class="upload-actions">
        <button id="upload-start-btn" class="upload-btn upload-btn-primary" disabled>
          <span class="upload-btn-icon">⬆</span>
          <span class="upload-btn-text">Upload</span>
        </button>
        <button id="upload-transcode-btn" class="upload-btn upload-btn-accent" hidden>
          <span class="upload-btn-icon">⚡</span>
          <span class="upload-btn-text">Transcode &amp; Upload</span>
        </button>
        <button id="upload-change-btn" class="upload-btn upload-btn-outline">
          Change file
        </button>
      </div>
    </div>

    <!-- ── Progress ── -->
    <div id="upload-progress-section" class="upload-progress-section" hidden>
      <div class="upload-progress-track">
        <div class="upload-progress-fill" id="upload-progress-fill"></div>
      </div>
      <div class="upload-progress-info">
        <span class="upload-progress-text" id="upload-progress-text">Starting upload…</span>
        <span class="upload-progress-pct" id="upload-progress-pct">0%</span>
      </div>
      <div class="upload-progress-detail" id="upload-progress-detail"></div>
    </div>

    <!-- ── Result ── -->
    <div id="upload-result-section" class="upload-result-section" hidden>
      <div class="upload-result-card" id="upload-result-card">
        <div class="upload-result-icon" id="upload-result-icon">✓</div>
        <div class="upload-result-body">
          <span class="upload-result-title" id="upload-result-title">Upload complete!</span>
          <span class="upload-result-detail" id="upload-result-detail"></span>
        </div>
      </div>
      <div id="upload-result-actions" class="upload-result-actions">
        <button id="upload-open-watch" class="upload-btn upload-btn-primary">▶ Watch</button>
        <button id="upload-open-studio" class="upload-btn upload-btn-outline">✏ Edit metadata</button>
        <button id="upload-open-browse" class="upload-btn upload-btn-ghost">Browse collection</button>
      </div>
      <div id="upload-error-actions" class="upload-error-actions" hidden>
        <button id="upload-retry-btn" class="upload-btn upload-btn-primary">🔄 Retry</button>
        <button id="upload-change-btn-2" class="upload-btn upload-btn-outline">Choose different file</button>
      </div>
    </div>
  </div>
</div>
`;

// ── Mode Toggle ────────────────────────────────────────────────────────

function bindModeToggle(): void {
  const s3Btn = document.getElementById("upload-mode-s3")!;
  const localBtn = document.getElementById("upload-mode-local")!;
  const note = document.getElementById("upload-mode-note")!;

  const updateMode = (mode: "s3" | "local") => {
    state.uploadMode = mode;
    s3Btn.classList.toggle("active", mode === "s3");
    localBtn.classList.toggle("active", mode === "local");

    if (mode === "s3") {
      const bucket = window.ZMBC_S3_UPLOAD_BUCKET || "media server";
      note.innerHTML = `Uploads to <strong>${escapeHtml(bucket)}</strong> via presigned POST.`;
      if (!window.ZMBC_S3_UPLOAD_URL) {
        note.innerHTML +=
          ' <span class="upload-mode-warning">⚠ Not configured — set <code>ZMBC_S3_UPLOAD_URL</code>.</span>';
      }
    } else {
      note.textContent = "Saved to your browser's local collection (IndexedDB). Accessible from the browse view.";
    }
  };

  s3Btn.addEventListener("click", () => updateMode("s3"));
  localBtn.addEventListener("click", () => updateMode("local"));

  // Set initial mode based on config
  if (!window.ZMBC_S3_UPLOAD_URL) {
    updateMode("local");
  }
}

// ── File Handling ──────────────────────────────────────────────────────

async function handleFile(file: File): Promise<void> {
  state.file = file;
  state.result = "idle";
  state.progress = 0;

  const ext = file.name.split(".").pop()?.toLowerCase() || "";

  if (ext === "avi") {
    await handleAviFile(file);
    return;
  }

  // ── .zmbc flow ──
  state.fileType = "zmbc";

  const statusEl = document.getElementById("upload-status")!;
  statusEl.textContent = "Reading file…";

  try {
    const bytes = new Uint8Array(await file.arrayBuffer());
    state.bytes = bytes;

    // Parse header via WASM decoder
    const decoder = new Decoder();
    await decoder.initWasm();

    // Read just the header by creating a blob URL for the bytes
    const blob = new Blob([bytes], { type: "application/octet-stream" });
    const url = URL.createObjectURL(blob);

    let header: HeaderInfo | null = null;
    try {
      header = await decoder.loadStreaming(url);
    } catch {
      // Fallback: try to read header directly
    }

    URL.revokeObjectURL(url);

    if (header) {
      state.header = header;
      state.frameCount = decoder.frameCount;
      statusEl.textContent = `Ready to upload: ${file.name}`;
      statusEl.className = "upload-status ready";
    } else {
      state.header = null;
      state.frameCount = 0;
      statusEl.textContent = "Could not parse .zmbc header, but file will be uploaded as-is.";
      statusEl.className = "upload-status warn";
    }

    updateFileInfo();
    updateAviSettings(false);
    updateUI();
  } catch (e: any) {
    statusEl.textContent = `Error reading file: ${e.message}`;
    statusEl.className = "upload-status error";
  }
}

// ── AVI File Handling ──────────────────────────────────────────────────

async function handleAviFile(file: File): Promise<void> {
  state.fileType = "avi";
  state.encodedZmbcBytes = null;
  state.encoding = false;
  state.encodeProgress = 0;

  const statusEl = document.getElementById("upload-status")!;
  statusEl.textContent = "Probing AVI file…";

  try {
    const bytes = new Uint8Array(await file.arrayBuffer());
    state.bytes = bytes;

    if (!state.encoderWasmReady) {
      statusEl.textContent = "Encoder WASM not available. Cannot transcode .avi files.";
      statusEl.className = "upload-status error";
      return;
    }

    let meta: AviMetadata | null = null;
    try {
      meta = probe_avi_details(bytes) ?? null;
    } catch {
      // Not a parseable AVI
    }

    if (!meta) {
      statusEl.textContent = "Could not parse this file as AVI.";
      statusEl.className = "upload-status error";
      return;
    }

    if (!meta.is_zmbv) {
      statusEl.textContent = "This AVI does not contain a ZMBV video stream.";
      statusEl.className = "upload-status error";
      return;
    }

    state.aviMeta = meta;
    statusEl.textContent = `Ready to transcode: ${file.name}`;
    statusEl.className = "upload-status ready";

    updateAviInfo(meta);
    updateAviSettings(true);
    updateUI();
  } catch (e: any) {
    statusEl.textContent = `Error reading AVI: ${e.message}`;
    statusEl.className = "upload-status error";
  }
}

// ── AVI Info Display ───────────────────────────────────────────────────

function updateAviInfo(meta: AviMetadata): void {
  const nameEl = document.getElementById("upload-file-name")!;
  const sizeEl = document.getElementById("upload-file-size")!;
  const gridEl = document.getElementById("upload-file-info-grid")!;

  nameEl.textContent = state.file?.name || "";
  sizeEl.textContent = state.file ? formatSize(state.file.size) : "";

  const fps = meta.fps_num / meta.fps_den;
  const duration = meta.frame_count / fps;
  const mins = Math.floor(duration / 60);
  const secs = Math.floor(duration % 60);

  const rows: { label: string; value: string }[] = [
    { label: "Type", value: "AVI (ZMBV)" },
    { label: "Resolution", value: `${meta.width} × ${meta.height}` },
    { label: "Frames", value: meta.frame_count.toLocaleString() },
    { label: "Framerate", value: `${meta.fps_num}/${meta.fps_den} (${fps.toFixed(4)} fps)` },
    { label: "Duration", value: `${mins}:${secs.toString().padStart(2, "0")}` },
  ];

  if (meta.has_audio) {
    const freq = meta.audio_sample_rate >= 1000
      ? `${(meta.audio_sample_rate / 1000).toFixed(1)} kHz`
      : `${meta.audio_sample_rate} Hz`;
    const chLabel = meta.audio_channels === 1 ? "Mono" : meta.audio_channels === 2 ? "Stereo" : `${meta.audio_channels} ch`;
    rows.push({ label: "Audio", value: `PCM · ${chLabel} · ${freq}` });
  } else {
    rows.push({ label: "Audio", value: "No audio stream" });
  }

  rows.push({ label: "Destination", value: ".zmbc" });

  gridEl.innerHTML = rows
    .map(
      (r) => `
    <div class="upload-info-cell">
      <span class="upload-info-label">${r.label}</span>
      <span class="upload-info-value">${r.value}</span>
    </div>
  `
    )
    .join("");
}

function updateAviSettings(show: boolean): void {
  const el = document.getElementById("upload-avi-settings")!;
  el.hidden = !show;
}

function updateCompressionUI(): void {
  const row = document.getElementById("upload-zstd-level-row")!;
  row.style.display = state.compressionMode === 1 ? "flex" : "none";
}

// ── File Info Display ─────────────────────────────────────────────────

function updateFileInfo(): void {
  const infoEl = document.getElementById("upload-file-info")!;
  const nameEl = document.getElementById("upload-file-name")!;
  const sizeEl = document.getElementById("upload-file-size")!;
  const gridEl = document.getElementById("upload-file-info-grid")!;

  nameEl.textContent = state.file?.name || "";
  sizeEl.textContent = state.file ? formatSize(state.file.size) : "";

  const h = state.header;
  const rows: { label: string; value: string }[] = [];

  if (h) {
    rows.push({ label: "Resolution", value: `${h.width} × ${h.height}` });
    rows.push({ label: "Frames", value: state.frameCount.toLocaleString() });
    const fps = h.framerate_num / h.framerate_den;
    rows.push({ label: "Framerate", value: `${h.framerate_num}/${h.framerate_den} (${fps.toFixed(4)} Hz)` });
    rows.push({ label: "Pixel Format", value: pixelFormatLabel(h.pixel_format) });
    rows.push({ label: "Compression", value: h.compression === 0 ? "Zlib" : "Zstd" });
    rows.push({ label: "Audio", value: audioLabel(h.audio_codec) });
  }

  rows.push({ label: "File Size", value: state.file ? formatSize(state.file.size) : "?" });

  gridEl.innerHTML = rows
    .map(
      (r) => `
    <div class="upload-info-cell">
      <span class="upload-info-label">${r.label}</span>
      <span class="upload-info-value">${r.value}</span>
    </div>
  `
    )
    .join("");

  infoEl.hidden = false;
}

// ── AVI Transcode (Web Worker) ────────────────────────────────────────

function startAviTranscode(): void {
  if (!state.bytes || !state.aviMeta || state.encoding || state.uploading) return;

  const meta = state.aviMeta;
  console.log("[upload] Starting AVI transcode", {
    file: state.file?.name,
    size: state.file ? `${(state.file.size / 1024 / 1024).toFixed(1)} MB` : "?",
    resolution: `${meta.width}×${meta.height}`,
    frames: meta.frame_count,
    fps: `${meta.fps_num}/${meta.fps_den}`,
    compression: state.compressionMode === 1 ? "zstd" : "zlib",
    zstdLevel: state.zstdLevel,
    gopSize: state.gopSize,
    uploadMode: state.uploadMode,
  });

  state.encoding = true;
  state.encodeProgress = 0;

  const settingsEl = document.getElementById("upload-avi-settings")!;
  const progressSection = document.getElementById("upload-progress-section")!;
  const actions = document.getElementById("upload-actions")!;
  const modeSection = document.getElementById("upload-mode-section")!;
  const dropZone = document.getElementById("upload-drop-zone")!;
  const transcodeBtn = document.getElementById("upload-transcode-btn") as HTMLButtonElement;
  const changeBtn = document.getElementById("upload-change-btn") as HTMLButtonElement;

  settingsEl.hidden = true;
  progressSection.hidden = false;
  actions.hidden = true;
  dropZone.classList.add("uploading");
  transcodeBtn.disabled = true;
  changeBtn.disabled = true;
  modeSection.classList.add("dimmed");

  const progressFill = document.getElementById("upload-progress-fill")!;
  const progressText = document.getElementById("upload-progress-text")!;
  const progressPct = document.getElementById("upload-progress-pct")!;
  const progressDetail = document.getElementById("upload-progress-detail")!;

  progressFill.classList.add("progress-indeterminate");
  progressFill.style.width = "30%";
  progressText.textContent = "Initializing encoder…";

  const fps = meta.fps_num / meta.fps_den;
  const seconds = meta.frame_count / fps;
  progressDetail.textContent = `${meta.frame_count.toLocaleString()} frames · ${seconds.toFixed(1)}s · ${meta.width}×${meta.height}`;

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
        state.encodeProgress = msg.progress;
        progressFill.style.width = `${pct}%`;
        progressPct.textContent = `${pct}%`;
        progressText.textContent = `Transcoding… ${pct}%`;
        // Log at milestones to avoid noise (every 10%, plus first/last)
        if (pct === 0 || pct === 100 || pct % 10 === 0) {
          console.log(`[upload] Transcode progress: ${pct}%`);
        }
        break;

      case "result":
        console.log("[upload] Transcode result received from worker");
        finishAviTranscode(msg.zmbcBytes as Uint8Array);
        break;

      case "error":
        console.error("[upload] Transcode error from worker:", msg.message);
        failAviTranscode(msg.message);
        break;
    }
  };

  worker.onerror = (err) => {
    console.error("[upload] Worker error event:", err.message || "Unknown");
    failAviTranscode(err.message || "Worker error");
  };

  progressText.textContent = "Encoding…";

  worker.postMessage({
    type: "encode",
    aviBytes: state.bytes,
    compressionMode: state.compressionMode,
    zstdLevel: state.zstdLevel,
    gopSize: state.gopSize,
  });

  console.log("[upload] Worker posted — waiting for response…");
}

function finishAviTranscode(zmbcBytes: Uint8Array): void {
  state.worker?.terminate();
  state.worker = null;
  state.encoding = false;
  state.encodedZmbcBytes = zmbcBytes;

  const kbSize = (zmbcBytes.length / 1024).toFixed(0);
  console.log(`[upload] Transcode complete: ${kbSize} KB — starting upload phase`);

  // Check if the user navigated away while encoding was in progress
  const container = document.querySelector(".upload-page");
  const abortSignal = (container as any)?.__uploadAbort?.signal;
  if (abortSignal?.aborted) {
    console.log("[upload] Aborted after transcode, skipping upload");
    return;
  }

  const progressFill = document.getElementById("upload-progress-fill");
  const progressText = document.getElementById("upload-progress-text");
  const progressPct = document.getElementById("upload-progress-pct");

  if (!progressFill || !progressText || !progressPct) {
    console.log("[upload] DOM gone after transcode, skipping upload");
    return; // DOM gone
  }

  progressFill.classList.remove("progress-indeterminate");
  progressFill.style.width = "100%";
  progressPct.textContent = "100%";
  progressText.textContent = "Transcode complete! Starting upload…";

  // Auto-start upload with the encoded .zmbc bytes
  const baseName = (state.file?.name || "untitled").replace(/\.avi$/i, "");
  const zmbcFileName = `${baseName}.zmbc`;

  // Replace state with the encoded .zmbc
  state.fileType = "zmbc";
  state.bytes = zmbcBytes;

  // Re-read header from encoded bytes
  (async () => {
    try {
      if (abortSignal?.aborted) return;

      const decoder = new Decoder();
      await decoder.initWasm();

      if (abortSignal?.aborted) { (decoder as any).free?.(); return; }

      const blob = new Blob([zmbcBytes as BlobPart], { type: "application/octet-stream" });
      const url = URL.createObjectURL(blob);
      const header = await decoder.loadStreaming(url);
      URL.revokeObjectURL(url);

      if (abortSignal?.aborted) { (decoder as any).free?.(); return; }

      if (header) {
        state.header = header;
        state.frameCount = decoder.frameCount;
      }
      (decoder as any).free?.();
    } catch {
      // Header read is best-effort
    }

    if (abortSignal?.aborted) return;

    // Now start the upload with the encoded .zmbc bytes
    // Check DOM still exists before proceeding
    if (!document.getElementById("upload-progress-section")) return;

    const originalFile = state.file;
    state.file = new File([zmbcBytes as BlobPart], zmbcFileName, { type: "application/octet-stream" });

    await startUpload();

    // Restore original file reference for display
    if (!state.mediaUrl && originalFile) {
      state.file = originalFile;
    }
  })();
}

function failAviTranscode(message: string): void {
  console.error("[upload] Transcode failed:", message);
  state.worker?.terminate();
  state.worker = null;
  state.encoding = false;

  const progressSection = document.getElementById("upload-progress-section")!;
  const settingsEl = document.getElementById("upload-avi-settings")!;
  const transcodeBtn = document.getElementById("upload-transcode-btn") as HTMLButtonElement | null;
  const changeBtn = document.getElementById("upload-change-btn") as HTMLButtonElement | null;

  progressSection.hidden = true;
  settingsEl.hidden = false;
  if (transcodeBtn) transcodeBtn.disabled = false;
  if (changeBtn) changeBtn.disabled = false;

  const statusEl = document.getElementById("upload-status")!;
  statusEl.textContent = `Transcode failed: ${message}`;
  statusEl.className = "upload-status error";
}

// ── Upload ─────────────────────────────────────────────────────────────

async function startUpload(): Promise<void> {
  if (!state.bytes || !state.file || state.uploading) return;

  state.uploading = true;
  state.progress = 0;
  state.result = "idle";

  const progressSection = document.getElementById("upload-progress-section")!;
  const resultSection = document.getElementById("upload-result-section")!;
  const actions = document.getElementById("upload-actions")!;
  const modeSection = document.getElementById("upload-mode-section")!;
  const dropZone = document.getElementById("upload-drop-zone")!;
  const startBtn = document.getElementById("upload-start-btn") as HTMLButtonElement;
  const changeBtn = document.getElementById("upload-change-btn") as HTMLButtonElement;

  dropZone.classList.add("uploading");
  actions.hidden = true;
  modeSection.classList.add("dimmed");
  startBtn.disabled = true;
  changeBtn.disabled = true;
  progressSection.hidden = false;
  resultSection.hidden = true;

  try {
    if (state.uploadMode === "s3") {
      await uploadToS3();
    } else {
      await saveToLocal();
    }

    state.result = "done";
    showResult(true);
  } catch (e: any) {
    state.result = "error";
    state.resultMessage = e.message || "Upload failed";
    showResult(false);
  } finally {
    state.uploading = false;
    dropZone.classList.remove("uploading");
    startBtn.disabled = false;
    changeBtn.disabled = false;
  }
}

// ── S3 Upload (Presigned POST) ────────────────────────────────────────

async function uploadToS3(): Promise<void> {
  const uploadUrl = window.ZMBC_S3_UPLOAD_URL;
  if (!uploadUrl) {
    throw new Error("S3 upload URL not configured (ZMBC_S3_UPLOAD_URL)");
  }

  const fileName = state.file!.name;
  const fileSize = state.file!.size;
  const fileSizeMB = (fileSize / 1024 / 1024).toFixed(1);
  console.log(`[upload] S3 upload: "${fileName}" (${fileSizeMB} MB) to ${uploadUrl}`);

  updateProgress(0.05, "Requesting upload token…");

  // 1. Fetch presigned POST details
  let presignedUrl: string;
  let presignedFields: Record<string, string> = {};

  try {
    console.log("[upload] Requesting presigned POST token…");
    const resp = await fetch(uploadUrl, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        filename: fileName,
        fileSize,
        contentType: "application/octet-stream",
      }),
      signal: AbortSignal.timeout(TIMEOUT_S3_PRESIGNED),
    });

    if (!resp.ok) {
      const text = await resp.text().catch(() => "");
      throw new Error(`Presigned POST request failed (HTTP ${resp.status}): ${text}`);
    }

    const data = await resp.json();
    presignedUrl = data.url || data.presigned_url || uploadUrl;
    presignedFields = data.fields || {};
    console.log("[upload] Presigned token received");
  } catch (e: any) {
    if (e.name === "TimeoutError") {
      console.error("[upload] Presigned request timed out");
      throw new Error("Presigned POST request timed out. Is the server running?");
    }
    console.error("[upload] Presigned request failed:", e.message);
    throw e;
  }

  updateProgress(0.1, "Uploading to media server…");
  console.log("[upload] Starting XHR upload…");

  // 2. Upload via XMLHttpRequest for progress tracking
  const formData = new FormData();

  // Add presigned fields (the server includes the policy, signature, etc.)
  for (const [key, value] of Object.entries(presignedFields)) {
    formData.append(key, value);
  }

  // The file must be the last field for S3-compatible presigned POST
  const blob = new Blob([state.bytes!.buffer as ArrayBuffer], { type: "application/octet-stream" });
  formData.append("file", blob, fileName);

  await new Promise<void>((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open("POST", presignedUrl, true);

    let lastLoggedPct = -1;

    xhr.upload.onprogress = (e) => {
      if (e.lengthComputable) {
        const pct = 0.1 + (e.loaded / e.total) * 0.85; // 10%–95%
        updateProgress(pct, `Uploading… ${Math.round(pct * 100)}%`);
        // Log at 25%, 50%, 75%, 95% milestones
        const milestone = Math.round(pct * 100);
        if (milestone >= lastLoggedPct + 25) {
          lastLoggedPct = milestone - (milestone % 25);
          console.log(`[upload] Upload progress: ${lastLoggedPct}% (${(e.loaded / 1024 / 1024).toFixed(1)} MB / ${(e.total / 1024 / 1024).toFixed(1)} MB)`);
        }
      }
    };

    xhr.onload = () => {
      if (xhr.status >= 200 && xhr.status < 300) {
        console.log("[upload] XHR upload complete");
        updateProgress(1.0, "Upload complete!");
        resolve();
      } else {
        let msg = `Upload failed (HTTP ${xhr.status})`;
        try {
          const body = JSON.parse(xhr.responseText);
          if (body.message) msg = body.message;
        } catch {}
        console.error("[upload] Upload HTTP error:", xhr.status, msg);
        reject(new Error(msg));
      }
    };

    xhr.onerror = () => {
      console.error("[upload] XHR network error");
      reject(new Error("Network error during upload"));
    };
    xhr.ontimeout = () => {
      console.error("[upload] XHR upload timed out");
      reject(new Error("Upload timed out"));
    };
    xhr.timeout = 600000; // 10 min

    xhr.send(formData);
  });

  updateProgress(1.0, "Upload complete!");

  // Compute the media URL for redirecting to studio
  const cdnBase = (window.ZMBC_CDN_BASE_URL || "").replace(/\/+$/, "");
  const objectKey = `zmbc-tv/${state.file!.name}`;
  state.mediaUrl = cdnBase ? `${cdnBase}/${objectKey}` : `/${objectKey}`;
  console.log("[upload] Media URL:", state.mediaUrl);

  // After S3 upload success, auto-redirect to studio for metadata editing
  setTimeout(() => {
    navigate(`/studio?url=${encodeURIComponent(state.mediaUrl!)}`);
  }, 1800);
}

// ── Local Save (Fallback / Alternative) ────────────────────────────────

async function saveToLocal(): Promise<void> {
  const baseName = (state.file?.name || "untitled").replace(/\.zmbc$/i, "");
  const fileSizeKB = (state.bytes!.length / 1024).toFixed(0);
  console.log(`[upload] Saving to local: "${baseName}.zmbc" (${fileSizeKB} KB)`);

  updateProgress(0.1, "Saving to local collection…");

  const h = state.header;

  const payload = {
    title: baseName,
    description: "",
    tags: [] as string[],
    zmbcBlob: new Blob([state.bytes!.buffer as ArrayBuffer], { type: "application/octet-stream" }),
    thumbnailBlob: null,
    thumbnailMime: "",
    fileSize: state.bytes!.length,
    width: h?.width ?? 0,
    height: h?.height ?? 0,
    frameCount: state.frameCount,
    framerateNum: h?.framerate_num ?? 0,
    framerateDen: h?.framerate_den ?? 1,
    pixelFormat: h?.pixel_format ?? 0x20,
    compression: h?.compression ?? 1,
    audioCodec: h?.audio_codec ?? 0,
    visibility: "public" as const,
  };

  // Fall back to AVI metadata when .zmbc header isn't available
  // (shouldn't happen for encoded bytes, but be defensive)
  if (!state.header && state.aviMeta) {
    payload.width = state.aviMeta.width;
    payload.height = state.aviMeta.height;
    payload.frameCount = state.aviMeta.frame_count;
    payload.framerateNum = state.aviMeta.fps_num;
    payload.framerateDen = state.aviMeta.fps_den;
    payload.compression = state.compressionMode;
    payload.audioCodec = state.aviMeta.has_audio ? 1 : 0;
  }

  if (!state.header && !state.aviMeta) {
    console.error("[upload] Cannot save: no metadata available");
    throw new Error("Cannot save to local collection: no metadata available.");
  }

  updateProgress(0.5, "Writing to IndexedDB…");
  console.log("[upload] Writing to IndexedDB…");
  const video = await addVideo(payload);

  state.savedVideoId = video.id;
  console.log(`[upload] Saved to local: video.id=${video.id}`);

  updateProgress(1.0, "Saved to local collection!");
}

// ── Progress Updates ───────────────────────────────────────────────────

function updateProgress(pct: number, text: string): void {
  state.progress = pct;

  const fill = document.getElementById("upload-progress-fill")!;
  const textEl = document.getElementById("upload-progress-text")!;
  const pctEl = document.getElementById("upload-progress-pct")!;

  fill.style.width = `${Math.round(pct * 100)}%`;
  textEl.textContent = text;
  pctEl.textContent = `${Math.round(pct * 100)}%`;
}

// ── Result Display ─────────────────────────────────────────────────────

function showResult(success: boolean): void {
  const progressSection = document.getElementById("upload-progress-section")!;
  const resultSection = document.getElementById("upload-result-section")!;
  const resultCard = document.getElementById("upload-result-card")!;
  const resultIcon = document.getElementById("upload-result-icon")!;
  const resultTitle = document.getElementById("upload-result-title")!;
  const resultDetail = document.getElementById("upload-result-detail")!;
  const resultActions = document.getElementById("upload-result-actions")!;
  const errorActions = document.getElementById("upload-error-actions")!;
  const modeSection = document.getElementById("upload-mode-section")!;

  setTimeout(() => {
    progressSection.hidden = true;
    resultSection.hidden = false;

    if (success) {
      resultCard.className = "upload-result-card success";
      resultIcon.textContent = "✓";
      resultIcon.className = "upload-result-icon success";

      const mode = state.uploadMode === "s3" ? "uploaded to media server" : "saved to local collection";
      resultTitle.textContent = "Upload complete!";

      let detail = `${escapeHtml(state.file?.name || "")} ${mode}.`;
      if (state.uploadMode === "local" && state.savedVideoId) {
        detail += " You can now watch it, edit metadata, or browse your collection.";
      } else if (state.uploadMode === "s3") {
        detail += " Redirecting to studio for metadata editing…";
      }
      resultDetail.innerHTML = detail;

      resultActions.hidden = false;
      errorActions.hidden = true;
    } else {
      resultCard.className = "upload-result-card error";
      resultIcon.textContent = "✗";
      resultIcon.className = "upload-result-icon error";
      resultTitle.textContent = "Upload failed";
      resultDetail.textContent = state.resultMessage;

      resultActions.hidden = true;
      errorActions.hidden = false;
    }

    modeSection.classList.remove("dimmed");
  }, 300);
}

// ── UI Updates ─────────────────────────────────────────────────────────

function updateUI(): void {
  const fileInfo = document.getElementById("upload-file-info")!;
  const actions = document.getElementById("upload-actions")!;
  const startBtn = document.getElementById("upload-start-btn") as HTMLButtonElement;
  const transcodeBtn = document.getElementById("upload-transcode-btn") as HTMLButtonElement;
  const dropZone = document.getElementById("upload-drop-zone")!;

  const hasFile = state.bytes !== null;
  fileInfo.hidden = !hasFile;
  dropZone.classList.toggle("has-file", hasFile);

  if (!hasFile) {
    actions.hidden = true;
    return;
  }

  // Show/hide appropriate action buttons based on file type
  const isAvi = state.fileType === "avi";
  startBtn.hidden = isAvi;
  transcodeBtn.hidden = !isAvi;
  actions.hidden = false;

  startBtn.disabled = state.uploading || state.encoding;
  transcodeBtn.disabled = state.uploading || state.encoding || !state.encoderWasmReady;

  updateCompressionUI();
}

// ── Helpers ────────────────────────────────────────────────────────────


