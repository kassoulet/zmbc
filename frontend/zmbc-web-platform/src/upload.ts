/**
 * Upload view — drag-and-drop .zmbc upload portal with progress and presigned POST.
 *
 * Route: `#/upload`
 *
 * Uploads .zmbc files to an S3-compatible object store via presigned POST.
 *
 * Config (set before page load):
 *   window.ZMBC_S3_UPLOAD_URL    — presigned POST endpoint
 *   window.ZMBC_S3_UPLOAD_BUCKET — bucket name for display
 *   window.ZMBC_CDN_BASE_URL     — CDN base URL for watch/studio links
 *   window.ZMBC_MEDIA_BASE_URL   — media base URL (see `./media-base`)
 */

import { TIMEOUT_S3_PRESIGNED, TIMEOUT_UPLOAD_COMPLETE } from "zmbc-web-player-shared/timeouts";
import { HeaderInfo } from "zmbc-web-player-shared/decoder";
import { escapeHtml } from "zmbc-web-player-shared/dom";
import { formatSize, setupDropZone } from "zmbc-web-player-shared/dom-helpers";
import { navigate } from "./router";
import { apiFetch, getCurrentUser, renderAuthButton, requireAuth } from "./auth";
import { resolveLinkUrl, resolveMediaUrl, uploadEndpoint, uploadBucket, mediaBase, linkBase, apiBase, s3UploadToken, av1BudgetBytes, av1EncodeEnabled, av1ThresholdBps } from "./media-base";
import {
  audioCodecMode,
  compressionMode,
  hasForcedTranscodeSettings,
  resolveTranscodeSettings,
  type TranscodeSettings,
} from "./transcode-config";
import { webCodecsOpusEncodeSupported } from "./opus-encode";
import { pixelFormatLabel, audioLabel, compressionLabel } from "zmbc-web-player-shared/format-helpers";
import encoderInit, { probe_avi_details, type AviMetadata } from "zmbc-encoder-wasm";
import { PouetSearch, type PouetCandidate, type RankStatus } from "zmbc-web-player-shared/pouet";
import {
  parseGopStats,
  parseZmbcHeader,
  type GopStatsResult,
  pixelFormatLabel as gopPixelLabel,
} from "zmbc-web-player-shared/gop-stats";
import { metaEntriesFromPayload, readMetaPairs, withMetaChunk } from "zmbc-web-player-shared/meta-stamp";
import { parseMkvHeader } from "zmbc-web-player-shared/mkv-demux";
import { dbg } from "./debug";
import { invalidateCatalog } from "./manifest";
import { EtaTracker } from "./eta";
import {
  hideStreamProgress,
  initialStreamView,
  paintStreamProgress,
  streamProgressFor,
  type EncodeProgressMessage,
} from "./transcode-progress";
import {
  AV1_QUANTIZER,
  AV1_KEYFRAME_INTERVAL_SECS,
  AV1_BITRATE_KBPS,
  AV1_MAX_BITRATE_KBPS,
} from "./av1-encode";
import {
  analyseZmbcGops,
  buildEncodingReport,
  describeMkvHeader,
  encodingReportBlob,
  stampedCompressionLevel,
  zmbcAudioLabel,
  type ReportGop,
  type ReportSource,
  type ReportSourceFile,
} from "./encoding-report";

// Build-time values injected by Vite's `define` (same as media-base.ts)
declare const __ZMBC_MEDIA_BASE_URL__: string;
declare const __ZMBC_CDN_BASE_URL__: string;
declare const __ZMBC_S3_UPLOAD_URL__: string;
declare const __ZMBC_S3_UPLOAD_BUCKET__: string;
declare const __ZMBC_API_BASE_URL__: string;

/**
 * How much of a `.zmbc` to read for inspection.
 *
 * Covers the 44-byte header plus the at-start ZIDX index, whose entries are
 * 5 bytes each — 8 MiB holds well over a million GOPs, far past anything real,
 * while staying a rounding error against a multi-gigabyte file. The rest of the
 * file is never read: the upload body streams from the `File` itself.
 */
const ZMBC_HEAD_BYTES = 8 * 1024 * 1024;

/**
 * How much of a Matroska file to read for its `Info`/`Tracks` elements.
 *
 * They precede the first `Cluster`, so 1 MiB is far more than the header
 * needs while staying a rounding error against a rendition. The clusters
 * themselves are never re-read: the encode worker already walked them (see
 * `state.av1Gops`).
 */
const MKV_HEAD_BYTES = 1024 * 1024;

/**
 * Largest `.avi` the browser will attempt to transcode.
 *
 * Unlike a `.zmbc` upload — which streams and has no size limit — transcoding
 * needs the whole AVI in one `ArrayBuffer` *and* resident in wasm32 linear
 * memory: `AviReader::open(Cursor::new(avi_bytes))` parses it in place, and the
 * encoded output accumulates in the same 32-bit address space. V8 also caps a
 * single `ArrayBuffer` at 2 GiB on the builds this has to work on, so above
 * this the read itself cannot reliably succeed. Refuse with a pointer to the
 * CLI rather than letting the tab die mid-read.
 */
const AVI_MAX_BYTES = 2 * 1024 * 1024 * 1024;

/**
 * Media-type rule for an AVI transcode: pick lossless `.zmbc` below the
 * configured input video bitrate, and the HQ AV1 + Opus rendition at/above it
 * — past that the capture carries enough detail that a lossless `.zmbc` stops
 * being worth its size, so the browser encodes AV1 up front instead of making
 * one and then finding it over the served-size budget. Decided at probe time
 * in `handleAviFile`; the encode worker's Phase 0 (`preferAv1`) acts on it.
 *
 * The threshold is delivery configuration, not a codec constant: see
 * `media-base.ts` (`av1ThresholdBps`, `ZMBC_AV1_THRESHOLD_BPS`). A deployment
 * that turned browser AV1 encoding off (`ZMBC_AV1_ENCODE=0`) selects nothing
 * here and every capture ships as `.zmbc`.
 */
const av1Threshold = (): number => av1ThresholdBps();

// ── Types ──────────────────────────────────────────────────────────────

/**
 * What `upload-complete` reports back for an AV1 `.mkv` rendition.
 *
 * Every accepted rendition is catalogued: the Worker writes the `av1_mkv`
 * catalog row, so it is listed in browse and the page may link to
 * watch/studio. The in-pass thumbgrid, when the browser staged one, is its
 * thumbnail; without one the card shows none until a grid is rendered.
 */
interface Av1RenditionInfo {
  width: number;
  height: number;
  duration_ms: number;
  catalogued: boolean;
}

interface UploadState {
  file: File | null;
  bytes: Uint8Array | null;
  fileType: "zmbc" | "avi" | "mkv" | null;
  header: HeaderInfo | null;
  frameCount: number;
  uploading: boolean;
  progress: number;          // 0–1
  result: "idle" | "done" | "error";
  resultMessage: string;
  /** CDN/media URL for S3 uploads — used to redirect to studio after upload. */
  mediaUrl: string | null;
  // ── AVI transcode state ──
  aviMeta: AviMetadata | null;
  /** Several AVIs dropped together, sorted by name, to be joined into one
   *  video (each keeps its own resolution). Empty for a single file. `aviMeta`
   *  then describes the whole (largest size, summed frames). */
  aviFiles: File[];
  /** Each joined file's own probe result, parallel to `aviFiles`. */
  aviMetas: AviMetadata[];
  /** Probe-time media type: the input video bitrate is at/above the
   *  configured threshold (`av1ThresholdBps`), so the encode worker produces
   *  the HQ AV1 + Opus rendition instead of lossless `.zmbc`. */
  preferAv1: boolean;
  /** The capture(s) being transcoded, kept so the encoding can be redone
   *  later. `state.file` is replaced by the encoded output, so the originals
   *  have to be held here; only references are kept, never the bytes. Empty
   *  for a `.zmbc`/`.mkv` upload, which has no AVI source. */
  sourceFiles: File[];
  /** Upload the source AVI(s) beside the rendition (the "Upload the source
   *  .avi" checkbox, off by default). */
  keepSource: boolean;
  /** How many source parts were staged with the upload (0 when the user
   *  opted out, or when the source PUT failed). */
  sourceKept: number;
  /** Whether this browser can AV1-encode (WebCodecs). When the input bitrate
   *  selects AV1 and this is false there is nothing that can make the
   *  rendition — there is no server-side encoder — so transcoding is disabled
   *  rather than silently producing a `.zmbc` the screen didn't promise. */
  av1EncodeSupported: boolean;
  encoding: boolean;
  encodeProgress: number;
  encodedZmbcBytes: Uint8Array | null;
  /** Real-AVIF per-GOP contact sheet (Rust ravif in the encoder wasm — see
   *  the encode worker), uploaded alongside the .zmbc as
   *  `<stem>-thumbgrid.avif` so the studio has thumbnails the moment the
   *  upload lands. Rendered inside the encode worker for transcodes, or in
   *  a one-off worker in parallel with the .zmbc POST for direct uploads.
   *  Null when rendering failed or was skipped (the card then has no
   *  grid until one is rendered). */
  thumbgridAvif: Blob | null;
  /** 320×240 browse-card poster (`<stem>.thumb.avif`), rendered
   *  by the same worker call as `thumbgridAvif`. Null when not rendered. */
  posterAvif: Blob | null;
  /** Blob URL of `thumbgridAvif` kept alive for the on-page transcode
   *  preview (revoked on reset / route teardown). */
  thumbgridPreviewUrl: string | null;
  /** Set once an AV1 `.mkv` rendition has been accepted (and catalogued). */
  mkvInfo: Av1RenditionInfo | null;
  /** Keyframe count of a browser-encoded AV1 rendition — the `gop_count`
   *  stamped on its catalog row so the watch view sizes the thumbgrid. 0 for
   *  `.zmbc` (the container header carries it) and for a dropped-in `.mkv`. */
  gopCount: number;
  /** Per-cluster analysis of a browser-encoded AV1 rendition, walked by the
   *  encode worker while it still held the muxed bytes. Empty for a dropped
   *  `.mkv` — its clusters are never read into memory. */
  av1Gops: ReportGop[];
  /** Chroma of a browser-encoded AV1 rendition (`4:2:0` only on browsers
   *  without a 4:4:4 encoder). Null when this page encoded nothing. */
  av1Chroma: string | null;
  /** Integer scale the AV1 keyframe scan detected (0 = native). A 2× capture
   *  is coded at half its sides, so this is what the page reports as the
   *  rendition's real resolution. */
  av1Scale: number;
  /** Coded size of a browser-encoded AV1 rendition: its track size, which is
   *  the scan's base when `av1Scale` > 1. 0 when the file was not encoded
   *  here (the server reads a dropped-in `.mkv`). */
  av1Width: number;
  av1Height: number;
  /** When the encode worker was handed the source, for the report's
   *  `elapsed_ms`. Null when the delivered file was not encoded here. */
  encodeStartedAt: number | null;
  /** How long the encode took, captured when it finished (the worker is
   *  terminated by then). Null for a file that was not encoded on this page. */
  encodeElapsedMs: number | null;
  worker: Worker | null;
  /** Compression mode: 0 = zlib, 1 = zstd. */
  compressionMode: number;
  zstdLevel: number;
  gopSize: number;
  /** Audio codec for the transcode output. */
  audioCodec: TranscodeSettings["audioCodec"];
  flacLevel: number;
  opusBitrate: number;
  /** AV1 worst-quality quantizer (0–255 qindex, lower is better); the rate
   *  controller may use better frames but never worse. See `AV1_QUANTIZER`. */
  av1Quantizer: number;
  /** AV1 keyframe interval in seconds (also the GOP size). */
  av1KeyframeSecs: number;
  /** AV1 video encode workers; 0 = auto (pick from the core count). */
  av1Workers: number;
  /** Encode AV1 video with the bundled wasm rav1e encoder: this browser's
   *  WebCodecs encoder cannot do 4:4:4 (probed, never from the user agent). */
  preferWasmAv1: boolean;
  encoderWasmReady: boolean;
  // ── Pouët state ──
  pouet: PouetSearch;
  appliedPouetId: number | null;
  /** Compo-result status from the applied pouët production ("disqualified" /
   *  "n/a" / "not shown"), when it did not place numerically. Written to the
   *  meta payload unless the user types a real rank. */
  appliedRankStatus: RankStatus;
  /** Display name of the signed-in user (uploader), snapshot at page load.
   *  Null when not signed in — the field is simply omitted from the meta
   *  payload then (the studio stamps the uploader on first save). */
  uploader: string | null;
}

// ── State ──────────────────────────────────────────────────────────────

/**
 * Built-in code defaults for the AVI transcode, when no `ZMBC_TRANSCODE_*`
 * config is set: zstd at level 6 with Opus audio, chosen for upload speed —
 * level 6 encodes far faster than the level 19+ delivery setting. A
 * deployment that wants a different audio bitrate can raise it (see
 * `ZMBC_TRANSCODE_FORCED`).
 */
const TRANSCODE_CODE_DEFAULTS: TranscodeSettings = {
  compression: "zstd",
  zstdLevel: 6,
  gopSize: 255,
  audioCodec: "opus",
  flacLevel: 5,
  opusBitrate: 128,
};

/** Effective transcode settings: forced > configured defaults > code defaults. */
const effectiveTranscodeSettings = (): TranscodeSettings =>
  resolveTranscodeSettings(TRANSCODE_CODE_DEFAULTS);

const DEFAULT_STATE: UploadState = {
  file: null,
  bytes: null,
  fileType: null,
  header: null,
  frameCount: 0,
  uploading: false,
  progress: 0,
  result: "idle",
  resultMessage: "",
  mediaUrl: null,
  aviMeta: null,
  aviFiles: [],
  aviMetas: [],
  preferAv1: false,
  sourceFiles: [],
  keepSource: false,
  sourceKept: 0,
  av1EncodeSupported: false,
  encoding: false,
  encodeProgress: 0,
  encodedZmbcBytes: null,
  thumbgridAvif: null,
  posterAvif: null,
  thumbgridPreviewUrl: null,
  mkvInfo: null,
  gopCount: 0,
  av1Gops: [],
  av1Chroma: null,
  av1Scale: 0,
  av1Width: 0,
  av1Height: 0,
  encodeStartedAt: null,
  encodeElapsedMs: null,
  worker: null,
  compressionMode: 1,
  zstdLevel: 6,
  gopSize: 255,
  audioCodec: "opus" as TranscodeSettings["audioCodec"],
  flacLevel: 5,
  opusBitrate: 128,
  av1Quantizer: AV1_QUANTIZER,
  av1KeyframeSecs: AV1_KEYFRAME_INTERVAL_SECS,
  av1Workers: 0,
  preferWasmAv1: false,
  encoderWasmReady: false,
  pouet: new PouetSearch(applyUploadPouet),
  appliedPouetId: null,
  appliedRankStatus: null,
  uploader: null,
};

let state: UploadState = { ...DEFAULT_STATE };

/** Progress→ETA for the two phases of an upload (encode, then the PUT):
 *  separate windows, because their rates have nothing to do with each other. */
const encodeEta = new EtaTracker();
const uploadEta = new EtaTracker();

// ── Render ─────────────────────────────────────────────────────────────

export async function renderUpload(container: HTMLElement): Promise<void> {
  // An upload is an account action: the Worker refuses the presign, the
  // completion and the quota probe without a session, and it owns the catalog
  // row. Ask for the sign-in BEFORE the portal renders — otherwise a guest
  // picks a file, waits through a transcode (minutes of CPU) and is refused at
  // the last step, which is the worst possible time to find out.
  if (!(await getCurrentUser())) {
    if (!(await requireAuth(container, "upload videos"))) {
      // "Back" means back to browsing, not an empty portal behind the gate.
      navigate("/");
      return;
    }
  }

  // Terminate any previous worker
  state.worker?.terminate();
  state = { ...DEFAULT_STATE };
  // Apply the effective (configured/forced) transcode settings on top of the
  // per-page code defaults.
  const transcodeSettings = effectiveTranscodeSettings();
  state.compressionMode = compressionMode(transcodeSettings.compression);
  state.zstdLevel = transcodeSettings.zstdLevel;
  state.gopSize = transcodeSettings.gopSize;
  state.audioCodec = transcodeSettings.audioCodec;
  state.flacLevel = transcodeSettings.flacLevel;
  state.opusBitrate = transcodeSettings.opusBitrate;
  container.innerHTML = TEMPLATE;

  // Populate debug panel with environment variables
  const debugPanel = document.getElementById("upload-debug-panel");
  const debugVars = document.getElementById("upload-debug-vars");
  if (debugPanel && debugVars) {
    const vars = {
      "ZMBC_S3_UPLOAD_URL (window)": window.ZMBC_S3_UPLOAD_URL ?? "(not set)",
      "ZMBC_S3_UPLOAD_URL (build)": (typeof __ZMBC_S3_UPLOAD_URL__ === "string" ? __ZMBC_S3_UPLOAD_URL__ : "(not set)"),
      "ZMBC_S3_UPLOAD_BUCKET (window)": window.ZMBC_S3_UPLOAD_BUCKET ?? "(not set)",
      "ZMBC_S3_UPLOAD_BUCKET (build)": (typeof __ZMBC_S3_UPLOAD_BUCKET__ === "string" ? __ZMBC_S3_UPLOAD_BUCKET__ : "(not set)"),
      "ZMBC_S3_UPLOAD_TOKEN": "removed (was a repo var baked into the bundle)",
      "ZMBC_CDN_BASE_URL (window)": window.ZMBC_CDN_BASE_URL ?? "(not set)",
      "ZMBC_CDN_BASE_URL (build)": (typeof __ZMBC_CDN_BASE_URL__ === "string" ? __ZMBC_CDN_BASE_URL__ : "(not set)"),
      "ZMBC_MEDIA_BASE_URL (window)": window.ZMBC_MEDIA_BASE_URL ?? "(not set)",
      "ZMBC_MEDIA_BASE_URL (build)": (typeof __ZMBC_MEDIA_BASE_URL__ === "string" ? __ZMBC_MEDIA_BASE_URL__ : "(not set)"),
      "ZMBC_API_BASE_URL (window)": window.ZMBC_API_BASE_URL ?? "(not set)",
      "ZMBC_API_BASE_URL (build)": (typeof __ZMBC_API_BASE_URL__ === "string" ? __ZMBC_API_BASE_URL__ : "(not set)"),
      "uploadEndpoint()": uploadEndpoint(),
      "uploadBucket()": uploadBucket(),
      "mediaBase()": mediaBase(),
      "linkBase()": linkBase(),
      "apiBase()": apiBase(),
    };
    debugVars.textContent = Object.entries(vars).map(([k, v]) => `${k}: ${v}`).join("\n");
    // Toggle with Ctrl+Shift+D
    document.addEventListener("keydown", (e) => {
      if (e.ctrlKey && e.shiftKey && e.key === "D") {
        e.preventDefault();
        debugPanel.hidden = !debugPanel.hidden;
      }
    });
  }

  // Render auth button in header
  const authBtnContainer = document.getElementById("upload-auth-btn");
  if (authBtnContainer) {
    renderAuthButton(authBtnContainer);
  }

  syncTranscodeControls(container);
  updateTranscodeSettingsVisibility(container);

  // Register cleanup so main.ts can terminate worker and free WASM on route change
  (container as any).__uploadCleanup = () => {
    // Cancel the deferred auto-search — it must not fire on detached DOM
    // after teardown (same class of leak as the studio auto-search timer).
    if (_uploadAutoSearchTimer) {
      clearTimeout(_uploadAutoSearchTimer);
      _uploadAutoSearchTimer = null;
    }
    state.worker?.terminate();
    state.worker = null;
    state.encoding = false;
    // Free the AviMetadata wasm wrappers (wasm-bindgen objects aren't GC'd).
    clearAviMeta();
    if (state.thumbgridPreviewUrl) URL.revokeObjectURL(state.thumbgridPreviewUrl);
    state.thumbgridPreviewUrl = null;
    state.thumbgridAvif = null;
    state.posterAvif = null;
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

  // Snapshot the signed-in user for uploader attribution (best-effort — the
  // upload page is not auth-gated, so this is null for guests).
  const user = await getCurrentUser();
  state.uploader = user ? (user.name || user.username) : null;

  // Back button
  document.getElementById("upload-back")!.addEventListener("click", () => {
    navigate("/");
  });

  // Drop zone
  const dropZone = document.getElementById("upload-drop-zone")!;
  const fileInput = document.getElementById("upload-file-input") as HTMLInputElement;

  setupDropZone(dropZone, {
    onDrop: (files) => {
      if (files?.length) void handleFiles(Array.from(files));
    },
  });

  dropZone.addEventListener("click", () => {
    if (!state.uploading && !state.encoding) fileInput.click();
  });

  fileInput.addEventListener("change", () => {
    if (fileInput.files?.length) void handleFiles(Array.from(fileInput.files));
  });

  // Upload button (for .zmbc files)
  document.getElementById("upload-start-btn")!.addEventListener("click", startUpload);

  // Save as button (download .zmbc locally)
  document.getElementById("upload-save-btn")!.addEventListener("click", saveAs);

  // Transcode button (for .avi files)
  document.getElementById("upload-transcode-btn")!.addEventListener("click", startAviTranscode);

  // Download result buttons
  document.getElementById("upload-download-btn")?.addEventListener("click", downloadZmbc);
  document.getElementById("upload-download-meta-btn")?.addEventListener("click", downloadZmbcWithMeta);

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

  // Audio codec toggle (FLAC / Opus). Opus requires the browser's
  // AudioEncoder; a browser without it degrades the switch to FLAC only.
  const audioToggle = document.getElementById("upload-audio-toggle");
  if (audioToggle) {
    const opusBtn = audioToggle.querySelector<HTMLButtonElement>('[data-value="opus"]');
    void webCodecsOpusEncodeSupported().then((supported) => {
      if (!opusBtn) return;
      opusBtn.disabled = !supported;
      opusBtn.title = supported
        ? "Smaller files — decoded natively by every Chromium browser"
        : "Unavailable: this browser has no WebCodecs AudioEncoder";
      if (!supported && state.audioCodec === "opus") {
        state.audioCodec = "flac";
        const root = audioToggle.closest<HTMLElement>(".upload-page") ?? document.body;
        syncTranscodeControls(root);
      }
    });
    audioToggle.querySelectorAll(".toggle-btn").forEach((btn) => {
      btn.addEventListener("click", () => {
        if ((btn as HTMLButtonElement).disabled) return;
        audioToggle.querySelectorAll(".toggle-btn").forEach((b) => b.classList.remove("active"));
        (btn as HTMLElement).classList.add("active");
        state.audioCodec = (btn as HTMLElement).dataset.value === "opus" ? "opus" : "flac";
        updateAudioQualityUI(document);
      });
    });
    const flacSlider = document.getElementById("upload-flac-level") as HTMLInputElement;
    flacSlider.addEventListener("input", () => {
      state.flacLevel = parseInt(flacSlider.value, 10);
      document.getElementById("upload-flac-level-val")!.textContent = String(state.flacLevel);
    });
    const opusSlider = document.getElementById("upload-opus-bitrate") as HTMLInputElement;
    opusSlider.addEventListener("input", () => {
      state.opusBitrate = parseInt(opusSlider.value, 10);
      document.getElementById("upload-opus-bitrate-val")!.textContent = `${state.opusBitrate} kbps`;
    });
    updateAudioQualityUI(audioToggle);
  }

  // AV1 quality: constant quantizer, keyframe interval and worker count. The
  // same controls apply to a rendition produced up front for a high-bitrate
  // capture and to the over-budget fallback after the .zmbc pass.
  const av1Quantizer = document.getElementById("upload-av1-quantizer") as HTMLInputElement;
  av1Quantizer.addEventListener("input", () => {
    state.av1Quantizer = parseInt(av1Quantizer.value, 10);
    document.getElementById("upload-av1-quantizer-val")!.textContent = `q${state.av1Quantizer}`;
  });
  const av1Keyframe = document.getElementById("upload-av1-keyframe") as HTMLInputElement;
  av1Keyframe.addEventListener("input", () => {
    state.av1KeyframeSecs = parseInt(av1Keyframe.value, 10);
    document.getElementById("upload-av1-keyframe-val")!.textContent = `${state.av1KeyframeSecs} s`;
  });
  const av1Workers = document.getElementById("upload-av1-workers") as HTMLInputElement;
  av1Workers.addEventListener("input", () => {
    state.av1Workers = parseInt(av1Workers.value, 10);
    document.getElementById("upload-av1-workers-val")!.textContent =
      state.av1Workers > 0 ? String(state.av1Workers) : "Auto";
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

  // Keep the original AVI (off by default). The bytes are never read here:
  // `state.sourceFiles` holds the `File`s and the upload streams them from
  // disk, exactly like the video body.
  const keepSourceInput = document.getElementById("upload-keep-source") as HTMLInputElement | null;
  keepSourceInput?.addEventListener("change", () => {
    state.keepSource = keepSourceInput.checked;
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
    clearAviMeta();
    state.encodedZmbcBytes = null;
    if (state.thumbgridPreviewUrl) URL.revokeObjectURL(state.thumbgridPreviewUrl);
    state.thumbgridPreviewUrl = null;
    state.thumbgridAvif = null;
    state.posterAvif = null;
    state.encoding = false;
    state.encodeProgress = 0;
    state.result = "idle";
    state.progress = 0;
    state.mediaUrl = null;
    state.mkvInfo = null;
    state.gopCount = 0;
    state.preferAv1 = false;
    state.preferWasmAv1 = false;
    state.av1EncodeSupported = false;
    const mkvNote = document.getElementById("upload-mkv-note");
    if (mkvNote) mkvNote.hidden = true;
    updateAv1Note(false);
    updateUI();
    statusEl.textContent = "Drop a .zmbc, .avi or .mkv file to begin";
    document.getElementById("upload-progress-section")!.hidden = true;
    document.getElementById("upload-result-section")!.hidden = true;
    // Also hide transcode result and meta section
    const transcodeResult = document.getElementById("upload-transcode-result");
    if (transcodeResult) transcodeResult.hidden = true;
    const gopPanel = document.getElementById("upload-gop-panel");
    if (gopPanel) gopPanel.hidden = true;
    const metaSection = document.getElementById("upload-meta-section");
    if (metaSection) metaSection.style.display = "none";

    // Reset production fields (metadata form)
    clearMetaForm();
  };

  document.getElementById("upload-change-btn")!.addEventListener("click", resetToIdle);
  document.getElementById("upload-change-btn-2")?.addEventListener("click", resetToIdle);
  document.getElementById("upload-another-btn")!.addEventListener("click", resetToIdle);

  // Open actions
  document.getElementById("upload-open-watch")!.addEventListener("click", () => {
    const url = state.mediaUrl;
    if (url) navigate(`/player?url=${encodeURIComponent(url)}`);
  });
  document.getElementById("upload-open-studio")!.addEventListener("click", () => {
    const url = state.mediaUrl;
    if (url) {
      navigate(`/studio?url=${encodeURIComponent(url)}`);
    } else if (state.file) {
      navigate(
        `/studio?url=${encodeURIComponent(resolveMediaUrl("/lowres-stream/" + sanitizeFilename(state.file.name)))}`,
      );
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
      "You can still upload .zmbc and .mkv files.";
    document.getElementById("upload-content")!.appendChild(encoderNotice);
  }

  statusEl.textContent = "Drop a .zmbc, .avi or .mkv file to begin";
}

// ── Template ───────────────────────────────────────────────────────────

const TEMPLATE = `
<div class="upload-page">
  <header class="watch-header">
    <button id="upload-back" class="back-btn" aria-label="Back">←</button>
    <span class="logo-3d">lowres</span>
    <span class="watch-title">Upload Portal</span>
    <span class="watch-header-spacer" aria-hidden="true"></span>
    <div id="upload-auth-btn"></div>
    <div id="settings-slot"></div>
  </header>

  <div class="upload-content" id="upload-content">
    <!-- Debug panel (hidden by default, toggle with Ctrl+Shift+D) -->
    <div id="upload-debug-panel" class="upload-debug-panel" hidden>
      <details>
        <summary>🔧 Debug: Environment Variables</summary>
        <pre id="upload-debug-vars" style="font-size:11px;background:var(--bg);padding:8px;border:1px solid var(--border);border-radius:4px;overflow:auto;max-height:200px"></pre>
      </details>
    </div>

    <div class="upload-tagline">
      Upload your .zmbc or .avi captures to lowres.stream, or an AV1 + Opus
      .mkv rendition of one that is too large to store losslessly.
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
        <p class="upload-drop-text">Drop a .zmbc, .avi or .mkv file here (or several .avi files to join them)</p>
        <p class="upload-drop-hint">or click to browse</p>
        <p class="upload-drop-types">Supported: .zmbc, .avi &amp; .mkv — <span class="avi-note">AVI files are transcoded to .zmbc; MKV uploads must be AV1 + Opus</span></p>
        <input type="file" id="upload-file-input" accept=".zmbc,.avi,.mkv" multiple class="file-input"
               aria-label="Choose a .zmbc, .avi or .mkv file to upload, or several .avi files to join" />
      </div>
    </div>

    <div id="upload-status" class="upload-status">Ready</div>

    <!-- An AV1 .mkv is checked, stored and catalogued by the server. A rendition
         encoded here also carries its in-pass thumbgrid as the card thumbnail.
         Copy in handleMkvFile / showResult. -->
    <div id="upload-mkv-note" class="upload-mkv-note" hidden>
      <strong>AV1 + Opus MKV.</strong> The server checks the container, the video
      codec and the audio track before storing it, and the video then appears in
      the library. A browser-encoded rendition ships its own thumbnails; a file
      without them is listed with a plain card.
    </div>

    <!-- Media-type selection: a source above the .zmbc bitrate threshold is
         encoded as HQ AV1 instead. Toggled by updateAv1Note. -->
    <div id="upload-av1-note" class="upload-mkv-note" hidden>
      <strong>HQ AV1 + Opus.</strong> This capture's video bitrate is above the
      lossless <code>.zmbc</code> threshold, where <code>.zmbc</code> is
      sub-optimal — it will be encoded as AV1 + Opus MKV instead.
    </div>

    <!-- ── Settings Panel (AVI transcode) ── -->
    <div id="upload-avi-settings" class="upload-avi-settings" hidden>
      <h3 class="upload-settings-title">Transcode Settings</h3>
      <div id="upload-avi-settings-options">
        <div id="upload-lossless-settings">
          <h4 class="upload-settings-subtitle">Lossless .zmbc</h4>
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
              <input type="range" id="upload-zstd-level" class="setting-range" min="1" max="22" value="1" />
              <span class="range-value" id="upload-zstd-level-val">1</span>
            </div>
          </div>
          <div class="setting-row" id="upload-audio-row">
            <label class="setting-label">Audio codec</label>
            <div class="toggle-group" id="upload-audio-toggle">
              <button class="toggle-btn active" data-value="flac">FLAC</button>
              <button class="toggle-btn" data-value="opus">Opus</button>
            </div>
          </div>
          <div class="setting-row" id="upload-flac-level-row">
            <label class="setting-label" for="upload-flac-level">FLAC quality</label>
            <div class="range-group">
              <input type="range" id="upload-flac-level" class="setting-range" min="0" max="8" value="5" />
              <span class="range-value" id="upload-flac-level-val">5</span>
            </div>
            <p class="setting-note">Lossless at every level; higher uses more CPU for smaller files.</p>
          </div>
          <div class="setting-row">
            <label class="setting-label" for="upload-gop-size">GOP size</label>
            <div class="input-group">
              <input type="number" id="upload-gop-size" class="setting-input" min="1" max="255" value="255" />
              <span class="input-suffix">frames</span>
            </div>
          </div>
        </div>
        <!-- Shared by both outputs: a .zmbc encoded with Opus and every AV1
             rendition (which always carries Opus audio). -->
        <div class="setting-row" id="upload-opus-bitrate-row">
          <label class="setting-label" for="upload-opus-bitrate">Opus bitrate</label>
          <div class="range-group">
            <input type="range" id="upload-opus-bitrate" class="setting-range" min="32" max="256" step="8" value="128" />
            <span class="range-value" id="upload-opus-bitrate-val">128 kbps</span>
          </div>
        </div>
        <div id="upload-av1-settings">
          <h4 class="upload-settings-subtitle">AV1 + Opus</h4>
          <div class="setting-row">
            <label class="setting-label" for="upload-av1-quantizer">AV1 quality floor (quantizer)</label>
            <div class="range-group">
              <input type="range" id="upload-av1-quantizer" class="setting-range" min="0" max="255" value="${AV1_QUANTIZER}" />
              <span class="range-value" id="upload-av1-quantizer-val">q${AV1_QUANTIZER}</span>
            </div>
          </div>
          <div class="setting-row">
            <label class="setting-label" for="upload-av1-keyframe">Keyframe every</label>
            <div class="range-group">
              <input type="range" id="upload-av1-keyframe" class="setting-range" min="1" max="10" value="${AV1_KEYFRAME_INTERVAL_SECS}" />
              <span class="range-value" id="upload-av1-keyframe-val">${AV1_KEYFRAME_INTERVAL_SECS} s</span>
            </div>
          </div>
          <div class="setting-row">
            <label class="setting-label" for="upload-av1-workers">Encode workers</label>
            <div class="range-group">
              <input type="range" id="upload-av1-workers" class="setting-range" min="0" max="6" value="0" />
              <span class="range-value" id="upload-av1-workers-val">Auto</span>
            </div>
          </div>
          <p class="setting-note">
            Rate-controlled: mean ${AV1_BITRATE_KBPS / 1000} Mbps, peaks up to ${AV1_MAX_BITRATE_KBPS / 1000} Mbps over a second, with q${AV1_QUANTIZER} as the quality floor. Video is 10-bit 4:4:4 AV1 at speed preset 6. Audio is always Opus at the bitrate above.
          </p>
        </div>
      </div>
      <!-- The capture is stored beside the rendition, so the encoding can be
           redone later (a smaller bitrate, a newer AV1 encoder) without asking
           the uploader for the file again. Off by default; the size shown is
           what it adds to the upload. Deliberately OUTSIDE the options block:
           forced transcode settings hide that block, and this is not an
           encoding setting. -->
      <div class="setting-row" id="upload-keep-source-row">
        <label class="setting-label" for="upload-keep-source">Upload the source .avi</label>
        <div class="input-group">
          <input type="checkbox" id="upload-keep-source" />
          <span class="input-suffix" id="upload-keep-source-size"></span>
        </div>
        <p class="setting-note">Uploads the capture beside the video, so its encoding can be redone later.</p>
      </div>
    </div>



    <!-- ── Advanced GOP Info Panel ── -->
    <div id="upload-gop-panel" class="gop-info-panel" hidden>
      <button class="gop-info-toggle" id="upload-gop-toggle" aria-expanded="false">
        <span class="gop-info-toggle-icon" aria-hidden="true">▸</span>
        <span>Advanced Info</span>
        <span class="gop-info-toggle-summary" id="upload-gop-toggle-summary"></span>
      </button>
      <div class="gop-info-body" id="upload-gop-body" hidden>
        <div class="gop-info-chart-wrap">
          <canvas id="upload-gop-chart" class="gop-info-chart" role="img" aria-label="GOP size bar chart"></canvas>
        </div>
        <div class="gop-info-table-wrap">
          <table class="gop-info-table" id="upload-gop-table">
            <thead>
              <tr>
                <th scope="col">GOP</th>
                <th scope="col">Size</th>
                <th scope="col">Frames</th>
                <th scope="col">Dimensions</th>
                <th scope="col">Pixel Fmt</th>
                <th scope="col">Notes</th>
              </tr>
            </thead>
            <tbody id="upload-gop-tbody"></tbody>
          </table>
        </div>
      </div>
    </div>

    <!-- ── File Info ── -->      <div id="upload-file-info" class="upload-file-info" hidden>
      <div class="upload-file-info-header">
        <span class="upload-file-info-name" id="upload-file-name"></span>
        <span class="upload-file-info-size" id="upload-file-size"></span>
      </div>
      <!-- Per-file probe results when several AVIs are joined. -->
      <div class="upload-file-list" id="upload-file-list" hidden></div>
      <div class="upload-file-info-grid" id="upload-file-info-grid"></div>

      <!-- ── Metadata Editor ── -->
      <div id="upload-meta-section" class="upload-meta-section" style="display:none">
        <div class="studio-layout">
          <div class="studio-col studio-col-main">

            <!-- Pouët Search -->
            <section class="studio-card">
              <div class="studio-card-header">
                <span>🔍</span>
                <span class="fw-semibold">Pouët Production Lookup</span>
              </div>
              <div class="studio-card-body">
                <div class="pouet-search-row">
                  <input type="text" id="pouet-search-input" class="studio-input"
                         placeholder="Search Pouët by production name…"
                         aria-label="Search Pouët" />
                  <button id="pouet-search-btn" class="studio-btn studio-btn-primary">Search</button>
                </div>
                <div class="pouet-id-row">
                  <label class="studio-label-sm">Or enter Pouët ID:</label>
                  <div class="pouet-id-group">
                    <span class="pouet-id-prefix">#</span>
                    <input type="number" id="pouet-id-input" class="studio-input studio-input-sm"
                           placeholder="e.g. 26623" min="1" />
                    <button id="pouet-id-fetch-btn" class="studio-btn studio-btn-outline">Fetch</button>
                  </div>
                </div>
                <div id="pouet-status" class="pouet-status"></div>
                <div id="pouet-results" class="pouet-results"></div>
              </div>
            </section>

            <!-- Basic Metadata -->
            <section class="studio-card">
              <div class="studio-card-header">
                <span>🏷️</span>
                <span class="fw-semibold">Basic Metadata</span>
              </div>
              <div class="studio-card-body">
                <div class="studio-field">
                  <label for="meta-title" class="studio-label">Title</label>
                  <input type="text" id="meta-title" class="studio-input" placeholder="Production title" required />
                </div>
                <div class="studio-row">
                  <div class="studio-field">
                    <label for="meta-type" class="studio-label">Category</label>
                    <select id="meta-type" class="studio-select">
                      <option value="">—</option>
                      <option value="demo">Demo</option>
                      <option value="64k">64k Intro</option>
                      <option value="4k">4k Intro</option>
                      <option value="intro">Intro</option>
                      <option value="128k">128k</option>
                      <option value="invitation">Invitation</option>
                      <option value="music">Music</option>
                      <option value="bbstro">BBStro</option>
                      <option value="c64demo">C64 Demo</option>
                    </select>
                  </div>
                </div>
                <div class="studio-row">
                  <div class="studio-field">
                    <label for="meta-group" class="studio-label">Group / Author</label>
                    <input type="text" id="meta-group" class="studio-input" placeholder="e.g. Fairlight, TRSI" />
                  </div>
                  <div class="studio-field">
                    <label for="meta-platform" class="studio-label">Platform</label>
                    <input type="text" id="meta-platform" class="studio-input" placeholder="e.g. MS-DOS, Amiga, C64" />
                  </div>
                  <div class="studio-field">
                    <label for="meta-visibility" class="studio-label">Visibility</label>
                    <select id="meta-visibility" class="studio-select">
                      <option value="public" selected>🌐 Public — shown to everyone on the browse page</option>
                      <option value="unlisted">🔗 Unlisted — hidden from browse, accessible via direct link</option>
                      <option value="private">🔒 Private — hidden everywhere (requires direct URL access)</option>
                    </select>
                  </div>
                </div>
              </div>
            </section>

            <!-- Release Details -->
            <section class="studio-card">
              <div class="studio-card-header">
                <span>📅</span>
                <span class="fw-semibold">Release Details</span>
              </div>
              <div class="studio-card-body">
                <div class="studio-row">
                  <div class="studio-field">
                    <label for="meta-release-date" class="studio-label">Release Date</label>
                    <input type="date" id="meta-release-date" class="studio-input" />
                  </div>
                  <div class="studio-field">
                    <label for="meta-release-party" class="studio-label">Release Party</label>
                    <input type="text" id="meta-release-party" class="studio-input" placeholder="e.g. The Gathering" />
                  </div>
                </div>
                <div class="studio-row">
                  <div class="studio-field">
                    <label for="meta-compo" class="studio-label">Competition</label>
                    <input type="text" id="meta-compo" class="studio-input" placeholder="Compo name" />
                  </div>
                  <div class="studio-row studio-row-narrow">
                    <div class="studio-field">
                      <label for="meta-ranked" class="studio-label">Rank</label>
                      <input type="number" id="meta-ranked" class="studio-input" min="1" placeholder="e.g. 1" />
                    </div>
                    <div class="studio-field">
                      <label for="meta-popularity" class="studio-label">Popularity ⭐</label>
                      <input type="number" id="meta-popularity" class="studio-input" min="0" max="10" step="0.1" placeholder="0–10" />
                    </div>
                  </div>
                </div>
              </div>
            </section>

          </div>
        </div>
      </div>

      <div id="upload-actions" class="upload-actions">
        <button id="upload-start-btn" class="upload-btn upload-btn-primary" disabled>
          <span class="upload-btn-icon">⬆</span>
          <span class="upload-btn-text">Upload to lowres</span>
        </button>
        <button id="upload-save-btn" class="upload-btn upload-btn-outline" hidden>
          <span class="upload-btn-icon">💾</span>
          <span class="upload-btn-text">Save zmbc video</span>
        </button>
        <button id="upload-transcode-btn" class="upload-btn upload-btn-accent" hidden>
          <span class="upload-btn-icon">⚡</span>
          <span class="upload-btn-text">Transcode</span>
        </button>
        <button id="upload-change-btn" class="upload-btn upload-btn-outline">
          Cancel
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
      <!-- Per-pass readouts for the transcode. The Opus pre-pass and the video
           pass differ in duration by orders of magnitude, so each gets its own
           bar: a single combined percentage sat at 50% a couple of seconds into
           an encode that then ran for minutes. Hidden during the upload, which
           really does have one rate. -->
      <div class="stream-progress" id="upload-stream-progress" hidden>
        <div class="stream-row" id="upload-stream-audio-row">
          <span class="stream-label" id="upload-stream-audio-label">Audio · Opus</span>
          <div class="stream-track">
            <div class="stream-fill stream-fill-audio" id="upload-stream-audio-fill"></div>
          </div>
          <span class="stream-pct" id="upload-stream-audio-pct">0%</span>
        </div>
        <div class="stream-row">
          <span class="stream-label" id="upload-stream-video-label">Video · ZMBV → zstd</span>
          <div class="stream-track">
            <div class="stream-fill" id="upload-stream-video-fill"></div>
          </div>
          <span class="stream-pct" id="upload-stream-video-pct">0%</span>
        </div>
      </div>
    </div>

    <!-- ── Transcode Result (AVI → .zmbc) ── -->
    <div id="upload-transcode-result" class="upload-transcode-result" hidden>
      <div class="upload-result-card success">
        <div class="upload-result-icon success">✓</div>
        <div class="upload-result-body">
          <span class="upload-result-title">Transcode complete!</span>
          <span class="upload-result-detail" id="upload-transcode-detail"></span>
        </div>
      </div>
      <div class="upload-transcode-info" id="upload-transcode-info"></div>

      <!-- Client-generated thumbgrid preview (rendered during the
           transcode — shows the exact contact sheet uploaded as
           <stem>-thumbgrid.avif). Hidden until the grid is ready. -->
      <div class="upload-thumbgrid-preview" id="upload-thumbgrid-preview" hidden>
        <div class="upload-thumbgrid-header">
          <span class="fw-semibold">🖼️ Thumbnails ready</span>
          <span class="upload-thumbgrid-caption" id="upload-thumbgrid-caption"></span>
        </div>
        <div class="upload-thumbgrid-scroll">
          <img id="upload-thumbgrid-img" class="upload-thumbgrid-img"
               alt="Per-GOP thumbnails generated during the transcode" />
        </div>
      </div>

      <div class="upload-transcode-actions">
        <button id="upload-download-btn" class="upload-btn upload-btn-primary">
          <span class="upload-btn-icon">💾</span>
          <span class="upload-btn-text">Download .zmbc</span>
        </button>
        <button id="upload-download-meta-btn" class="upload-btn upload-btn-secondary">
          <span class="upload-btn-icon">📦</span>
          <span class="upload-btn-text">Download .zmbc + .meta.json</span>
        </button>
      </div>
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
        <button id="upload-another-btn" class="upload-btn upload-btn-outline">⬆ Upload another</button>
        <button id="upload-open-browse" class="upload-btn upload-btn-ghost">Browse collection</button>
      </div>
      <div id="upload-error-actions" class="upload-error-actions" hidden>
        <button id="upload-retry-btn" class="upload-btn upload-btn-primary">🔄 Retry</button>
        <button id="upload-change-btn-2" class="upload-btn upload-btn-outline">Cancel</button>
      </div>
    </div>

    <!-- ── Toast Notification ── -->
    <div id="upload-toast" class="toast" role="alert" aria-live="polite"></div>
  </div>
</div>
`;

/**
 * The `.zmbc` payload to upload or download, as a `Blob`.
 *
 * Always `state.file`: for a file picked from disk that is the original `File`,
 * which `FormData`/`XMLHttpRequest` streams from disk with no JS-heap cost, and
 * after an AVI transcode `finishAviTranscode` has already replaced `state.file`
 * with a `File` built from the encoded bytes. Building a `Blob` from
 * `state.bytes` instead — as this page used to — forced the whole file to be
 * resident just to hand it to the uploader.
 */
function uploadBody(): Blob | null {
  return state.file;
}

// ── File Handling ──────────────────────────────────────────────────────

/** Free the wasm probe results (wasm-bindgen objects aren't GC'd). */
function clearAviMeta(): void {
  for (const m of state.aviMetas) m.free?.();
  state.aviMetas = [];
  state.aviFiles = [];
  state.sourceFiles = [];
  state.sourceKept = 0;
  state.aviMeta?.free?.();
  state.aviMeta = null;
  // The last rendition's integer-scale detection described the last capture.
  state.av1Scale = 0;
  state.av1Width = 0;
  state.av1Height = 0;
  updateAviFileList();
}

/** Natural sort, so `part2.avi` comes before `part10.avi`. */
function sortByName(files: File[]): File[] {
  return [...files].sort((a, b) =>
    a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: "base" }),
  );
}

/** One file as before; several `.avi` files are joined, in name order. */
async function handleFiles(files: File[]): Promise<void> {
  if (files.length === 1) {
    await handleFile(files[0]);
    return;
  }
  const statusEl = document.getElementById("upload-status")!;
  if (!files.every((f) => f.name.toLowerCase().endsWith(".avi"))) {
    statusEl.textContent = "Several files can only be joined when they are all .avi captures.";
    statusEl.className = "upload-status error";
    return;
  }
  const sorted = sortByName(files);
  state.file = sorted[0];
  state.result = "idle";
  state.progress = 0;
  state.mkvInfo = null;
  state.gopCount = 0;
  await handleAviFiles(sorted);
}

async function handleFile(file: File): Promise<void> {
  const statusEl = document.getElementById("upload-status")!;

  const ext = file.name.split(".").pop()?.toLowerCase() || "";

  // Reject unsupported file types
  if (ext !== "zmbc" && ext !== "avi" && ext !== "mkv") {
    statusEl.textContent =
      `Unsupported file type: .${ext} — only .zmbc, .avi and .mkv files are accepted.`;
    statusEl.className = "upload-status error";
    return;
  }

  state.file = file;
  state.result = "idle";
  state.progress = 0;
  state.mkvInfo = null;
  state.gopCount = 0;
  clearAviMeta();

  if (ext === "avi") {
    await handleAviFile(file);
    return;
  }

  if (ext === "mkv") {
    await handleMkvFile(file);
    return;
  }

  // ── .zmbc flow ──
  state.fileType = "zmbc";

  statusEl.textContent = "Reading file…";

  try {
    // Read only the head. Everything this page needs from a `.zmbc` — the
    // 44-byte header and the complete at-start ZIDX index — lives at the front,
    // and the upload body streams straight off `state.file`. Reading the whole
    // file here used to crash the tab on multi-gigabyte uploads: it materialises
    // one contiguous multi-GB ArrayBuffer (over V8's per-buffer cap) and then
    // held it in `state.bytes` for the life of the page.
    const head = new Uint8Array(await file.slice(0, ZMBC_HEAD_BYTES).arrayBuffer());
    // No full-file buffer on this path — see `uploadBody()`.
    state.bytes = null;

    // Pure-TS header parse: the wasm decoder's loadFromArrayBuffer() clones the
    // whole file into wasm memory, which is exactly what must not happen here.
    const header = parseZmbcHeader(head);

    if (header) {
      state.header = header;
      state.frameCount = header.frame_count;
      statusEl.textContent = `Ready to upload: ${file.name}`;
      statusEl.className = "upload-status ready";
    } else {
      state.header = null;
      state.frameCount = 0;
      statusEl.textContent = "Could not parse .zmbc header, but file will be uploaded as-is.";
      statusEl.className = "upload-status warn";
    }

    updateFileInfo();
    showGopPanel(head, file.size);
    updateAviSettings(false);
    updateAv1Note(false);
    updateUI();
    showMetaSection();
    prefillMetaTitle(file.name);
    // Auto-search Pouët after a short delay (tracked so __uploadCleanup
    // can cancel it — must not fire on detached DOM after teardown).
    _uploadAutoSearchTimer = setTimeout(() => autoSearchPouet(), 800);
    state.pouet.bindEvents();
  } catch (e: any) {
    statusEl.textContent = `Error reading file: ${e.message}`;
    statusEl.className = "upload-status error";
  }
}

// ── AV1 MKV Handling ───────────────────────────────────────────────────

/**
 * An MKV with AV1 video + Opus audio: the rendition for a capture too large
 * or too noisy for the lossless `.zmbc` budget.
 *
 * Nothing is read in the browser: the container, codec and geometry checks
 * belong to the server (a bounded EBML
 * walk in the Worker), and the upload body streams straight off the `File`.
 *
 * A `.mkv` dropped here has no thumbgrid (only a browser-encoded rendition
 * carries its in-pass grid — see `finishAv1Encode`), so its card has no
 * thumbnail; it is catalogued like any other upload.
 */
async function handleMkvFile(file: File): Promise<void> {
  state.fileType = "mkv";
  state.bytes = null;
  state.header = null;
  state.frameCount = 0;
  state.mkvInfo = null;
  state.gopCount = 0;
  // Dropped in, not encoded here: its geometry is the server's to read.
  state.av1Width = 0;
  state.av1Height = 0;
  state.av1Scale = 0;
  state.thumbgridAvif = null;
  state.posterAvif = null;

  const statusEl = document.getElementById("upload-status")!;
  statusEl.textContent = `Ready to upload: ${file.name} — AV1 + Opus MKV, checked by the server`;
  statusEl.className = "upload-status ready";

  updateFileInfo();
  updateAviSettings(false);
  updateAv1Note(false);
  const note = document.getElementById("upload-mkv-note");
  if (note) note.hidden = false;
  updateUI();
}

// ── AVI File Handling ──────────────────────────────────────────────────

async function handleAviFile(file: File): Promise<void> {
  state.fileType = "avi";
  state.encodedZmbcBytes = null;
  state.encoding = false;
  state.encodeProgress = 0;
  // A rejected drop must not leave the previous file's metadata eligible for
  // transcoding (the drop dispatcher reuses `state.file` for the new file).
  clearAviMeta();
  state.preferAv1 = false;
  state.preferWasmAv1 = false;
  state.av1EncodeSupported = false;
  updateAv1Note(false);

  const statusEl = document.getElementById("upload-status")!;

  // Check the size BEFORE reading: past this the read is what kills the tab, so
  // a refusal has to come first to be of any use.
  if (file.size > AVI_MAX_BYTES) {
    statusEl.textContent =
      `This .avi is ${formatSize(file.size)} — browser transcoding is limited to 2 GB. ` +
      `Encode it with the zmbc-encoder CLI and upload the resulting .zmbc instead ` +
      `(.zmbc uploads have no size limit).`;
    statusEl.className = "upload-status error";
    state.bytes = null;
    updateUI();
    return;
  }

  if (!state.encoderWasmReady) {
    statusEl.textContent = "Encoder WASM not available. Cannot transcode .avi files.";
    statusEl.className = "upload-status error";
    return;
  }

  statusEl.textContent = "Probing AVI file…";

  try {
    const bytes = new Uint8Array(await file.arrayBuffer());
    state.bytes = bytes;

    let meta: AviMetadata | null = null;
    try {
      meta = probe_avi_details(bytes) ?? null;
    } catch {
      // Not a parseable AVI
    }

    if (!meta) {
      statusEl.textContent = "Could not parse this file as AVI.";
      statusEl.className = "upload-status error";
      updateAviInfo(null);
      updateAviSettings(false);
      updateUI();
      return;
    }

    if (!meta.is_zmbv) {
      statusEl.textContent = "This AVI does not contain a ZMBV video stream.";
      statusEl.className = "upload-status error";
      updateAviInfo(meta);
      updateAviSettings(false);
      updateUI();
      return;
    }

    state.aviMeta = meta;
    // The original bytes stay reachable (a reference only — nothing is read
    // here) so the upload can keep them beside the rendition.
    state.sourceFiles = [file];

    // Media type from the input (ZMBV) video bitrate: at/above the configured
    // threshold → HQ AV1. Lossless `.zmbc` is sub-optimal there, so the encode
    // worker produces AV1 up front (Phase 0, `preferAv1`) and the pre-encode
    // screen says so before the user clicks Transcode. The type follows the
    // bitrate alone — but only when the deployment kept browser AV1 encoding
    // on (`av1EncodeEnabled`); otherwise the capture ships as `.zmbc` like
    // every other one.
    state.preferAv1 = av1EncodeEnabled() && meta.video_bitrate_bps >= av1Threshold();
    // AV1 is encoded in the browser (WebCodecs) and nowhere else — no
    // server-side encoder exists — so when the bitrate selects AV1 the browser
    // must be able to make it. Probe lazily so the AV1 code stays out of this
    // page's main bundle; when unsupported, `updateUI` disables Transcode.
    // Probe whenever a rendition could be produced, not only when the input
  // bitrate rules `.zmbc` out: an over-budget `.zmbc` falls back to AV1 after
  // the pass, and by then the source is consumed — the encoder choice has to
  // be right before the worker starts.
  if (av1EncodeEnabled()) await probeAv1Encoder();

    // Probing is done: release the AVI buffer. The user may spend minutes on
    // the metadata form before clicking Transcode, and holding several hundred
    // MB (or several GB) across that wait is what turns a large file into a
    // dead tab. `doTranscode` re-reads from `state.file` on demand — which also
    // means a failed transcode can simply be retried.
    state.bytes = null;

    // Show file info + settings + transcode button — wait for user click
    updateAviInfo(meta);
    updateAviSettings(true);
    updateAv1Note(state.preferAv1);
    updateUI();

    dbg("[upload] AVI parsed, waiting for user to click Transcode:", {
      file: file.name,
      size: `${(file.size / 1024 / 1024).toFixed(1)} MB`,
      resolution: `${meta.width}×${meta.height}`,
      frames: meta.frame_count,
      fps: `${meta.fps_num}/${meta.fps_den}`,
      audio: meta.has_audio ? `${meta.audio_channels}ch ${meta.audio_sample_rate}Hz` : "none",
    });

    if (state.preferAv1 && !state.av1EncodeSupported) {
      statusEl.textContent = `AVI parsed: ${file.name} — this capture needs AV1, which this browser cannot encode`;
      statusEl.className = "upload-status error";
    } else {
      statusEl.textContent = `AVI parsed: ${file.name} (${meta.width}×${meta.height}, ${meta.frame_count} frames) — click Transcode to encode`;
      statusEl.className = "upload-status ready";
    }
  } catch (e: any) {
    statusEl.textContent = `Error reading AVI: ${e.message}`;
    statusEl.className = "upload-status error";
  }
}

/**
 * Several AVIs joined into one video. Each file is probed on its own (its
 * bytes are released straight away); the combined metadata the rest of the
 * page reads has the largest size, the summed frames and the first file's
 * audio layout, which every file must share.
 */
async function handleAviFiles(files: File[]): Promise<void> {
  state.fileType = "avi";
  state.encodedZmbcBytes = null;
  state.encoding = false;
  state.encodeProgress = 0;
  clearAviMeta();
  state.preferAv1 = false;
  state.preferWasmAv1 = false;
  state.av1EncodeSupported = false;
  updateAv1Note(false);

  const statusEl = document.getElementById("upload-status")!;
  const fail = (message: string, metas: AviMetadata[] = []) => {
    metas.forEach((m) => m.free?.());
    statusEl.textContent = message;
    statusEl.className = "upload-status error";
    clearAviMeta();
    updateAviSettings(false);
    updateUI();
  };

  const total = files.reduce((sum, f) => sum + f.size, 0);
  if (total > AVI_MAX_BYTES) {
    fail(
      `These .avi files total ${formatSize(total)} — browser transcoding is limited to 2 GB. ` +
        `Encode them with the zmbc-encoder CLI instead.`,
    );
    return;
  }
  if (!state.encoderWasmReady) {
    fail("Encoder WASM not available. Cannot transcode .avi files.");
    return;
  }

  const metas: AviMetadata[] = [];
  try {
    for (let i = 0; i < files.length; i++) {
      statusEl.textContent = `Probing ${files[i].name} (${i + 1}/${files.length})…`;
      statusEl.className = "upload-status";
      let meta: AviMetadata | null = null;
      try {
        meta = probe_avi_details(new Uint8Array(await files[i].arrayBuffer())) ?? null;
      } catch {
        // Not a parseable AVI
      }
      if (!meta) {
        fail(`Could not parse ${files[i].name} as AVI.`, metas);
        return;
      }
      metas.push(meta);
      if (!meta.is_zmbv) {
        fail(`${files[i].name} does not contain a ZMBV video stream.`, metas);
        return;
      }
      const first = metas[0];
      if (
        meta.has_audio !== first.has_audio ||
        (meta.has_audio &&
          (meta.audio_channels !== first.audio_channels ||
            meta.audio_sample_rate !== first.audio_sample_rate))
      ) {
        fail(
          `${files[i].name} has a different audio layout (channels / sample rate / present or not) ` +
            `than ${files[0].name}; every joined file must match.`,
          metas,
        );
        return;
      }
    }
  } catch (e: any) {
    fail(`Error reading AVI: ${e.message}`, metas);
    return;
  }

  const first = metas[0];
  const secondsOf = (m: AviMetadata) => m.frame_count / (m.fps_num / m.fps_den);
  const seconds = metas.reduce((sum, m) => sum + secondsOf(m), 0);
  // Copy wasm-bindgen's getters explicitly: they live on the prototype, so
  // spreading `first` copies none of them (`fps_num`/`fps_den` then read as
  // `undefined` and the progress line says "NaNs").
  const combined = {
    width: Math.max(...metas.map((m) => m.width)),
    height: Math.max(...metas.map((m) => m.height)),
    fps_num: first.fps_num,
    fps_den: first.fps_den,
    is_zmbv: first.is_zmbv,
    frame_count: metas.reduce((sum, m) => sum + m.frame_count, 0),
    has_audio: first.has_audio,
    audio_channels: first.audio_channels,
    audio_sample_rate: first.audio_sample_rate,
    audio_bits_per_sample: first.audio_bits_per_sample,
    // Duration-weighted, so a short high-bitrate file does not decide alone.
    video_bitrate_bps:
      seconds > 0 ? metas.reduce((sum, m) => sum + m.video_bitrate_bps * secondsOf(m), 0) / seconds : 0,
    free() {},
  } as unknown as AviMetadata;

  state.aviFiles = files;
  state.aviMetas = metas;
  state.aviMeta = combined;
  state.preferAv1 = av1EncodeEnabled() && combined.video_bitrate_bps >= av1Threshold();
  // Joined parts are retained one object per part, in join order.
  state.sourceFiles = [...files];
  // Probe whenever a rendition could be produced, not only when the input
  // bitrate rules `.zmbc` out: an over-budget `.zmbc` falls back to AV1 after
  // the pass, and by then the source is consumed — the encoder choice has to
  // be right before the worker starts.
  if (av1EncodeEnabled()) await probeAv1Encoder();

  updateAviInfo(combined);
  updateAviSettings(true);
  updateAv1Note(state.preferAv1);
  updateUI();

  const sizes = [...new Set(metas.map((m) => `${m.width}×${m.height}`))].join(", ");
  dbg("[upload] AVIs parsed for joining:", { files: files.map((f) => f.name), sizes });
  if (state.preferAv1 && !state.av1EncodeSupported) {
    statusEl.textContent = `${files.length} AVI files parsed — they need AV1, which this browser cannot encode`;
    statusEl.className = "upload-status error";
  } else {
    statusEl.textContent =
      `${files.length} AVI files will be joined in name order (${sizes}; ` +
      `${combined.frame_count} frames) — click Transcode to encode`;
    statusEl.className = "upload-status ready";
  }
}

// ── AVI Info Display ───────────────────────────────────────────────────

/**
 * Pick the AV1 video encoder for a source the bitrate rule selected. The
 * rendition is 10-bit 4:4:4 AV1; no shipping browser's WebCodecs can encode
 * that (Chrome caps out at 8-bit 4:4:4), so the bundled wasm rav1e encoder is
 * the encoder. Sets `state.preferWasmAv1` and `state.av1EncodeSupported`.
 *
 * The AV1 module is imported lazily so it stays out of this page's main
 * bundle.
 */
async function probeAv1Encoder(): Promise<void> {
  const { av1WasmEncodeSupported } = await import("./av1-encode");
  state.preferWasmAv1 = true;
  state.av1EncodeSupported = await av1WasmEncodeSupported();
}

/** Input video bitrate for the media-type rule, e.g. "1.42 Mbps". */
function formatBitrate(bps: number): string {
  if (!(bps > 0)) return "unknown";
  return bps >= 1_000_000
    ? `${(bps / 1_000_000).toFixed(2)} Mbps`
    : `${Math.round(bps / 1000)} kbps`;
}

/** The HQ-AV1 media-type notice on the pre-encode screen: say which rendition
 *  the input bitrate selected, or why it cannot be produced here. */
function updateAv1Note(show: boolean): void {
  const note = document.getElementById("upload-av1-note");
  if (!note) return;
  note.hidden = !show;

  // In forced AV1 mode there is no `.zmbc` pass, so the lossless settings do
  // not apply. Outside it both groups stay visible: an over-budget `.zmbc`
  // still falls back to AV1, and its quality has to be settable before that
  // is known. A deployment with browser AV1 off hides the group entirely.
  const lossless = document.getElementById("upload-lossless-settings");
  if (lossless) lossless.hidden = show;
  const av1Settings = document.getElementById("upload-av1-settings");
  if (av1Settings) av1Settings.hidden = !av1EncodeEnabled();

  if (!show) return;
  const wasmHint = state.preferWasmAv1
    ? ` <strong>10-bit 4:4:4 WASM encoder:</strong> the rendition is encoded at
       10-bit 4:4:4 (${AV1_BITRATE_KBPS / 1000} Mbps mean, ${AV1_MAX_BITRATE_KBPS / 1000} Mbps peak, speed 6) with the bundled rav1e WASM encoder — WebCodecs
       cannot encode 10-bit AV1 — so the encode runs on the CPU and a long
       capture takes a long time.`
    : "";
  const threshold = escapeHtml(formatBitrate(av1Threshold()));
  note.innerHTML = state.av1EncodeSupported
    ? `<strong>HQ AV1 + Opus.</strong> This capture's video bitrate is at or
       above the ${threshold} lossless <code>.zmbc</code> threshold, where
       <code>.zmbc</code> is sub-optimal — it will be encoded as AV1 + Opus MKV
       instead.${wasmHint}`
    : `<strong>Cannot transcode here.</strong> This capture's video bitrate is
       at or above the ${threshold} lossless <code>.zmbc</code> threshold, so it
       must ship as AV1 + Opus MKV — but this browser cannot encode AV1 with
       the bundled WASM encoder (WebCodecs Opus audio is missing) and there is
       no server-side encoder. Use the <code>zmbc-encoder</code> CLI, or a
       browser with WebCodecs audio encoding.`;
}

/** Per-file rows when several AVIs are joined: each file's own name, size,
 *  resolution, frames, framerate, duration and bitrate (the combined grid
 *  above is only a summary). */
function updateAviFileList(): void {
  const listEl = document.getElementById("upload-file-list");
  if (!listEl) return;
  const metas = state.aviMetas;
  if (metas.length < 2) {
    listEl.hidden = true;
    listEl.replaceChildren();
    return;
  }
  listEl.hidden = false;
  const title = document.createElement("div");
  title.className = "upload-file-list-title";
  title.textContent = `${metas.length} files — joined in name order`;
  const rows = metas.map((m, i) => {
    const file = state.aviFiles[i];
    const fps = m.fps_den > 0 ? m.fps_num / m.fps_den : 0;
    const seconds = fps > 0 ? m.frame_count / fps : 0;
    const mins = Math.floor(seconds / 60);
    const secs = Math.floor(seconds % 60);
    const audio = m.has_audio
      ? `${m.audio_channels === 1 ? "mono" : m.audio_channels === 2 ? "stereo" : `${m.audio_channels}ch`} ${m.audio_sample_rate} Hz`
      : "no audio";

    const row = document.createElement("div");
    row.className = "upload-file-row";
    const head = document.createElement("div");
    head.className = "upload-file-row-head";
    const name = document.createElement("span");
    name.className = "upload-file-row-name";
    name.textContent = file?.name ?? `File ${i + 1}`;
    const size = document.createElement("span");
    size.className = "upload-file-row-size";
    size.textContent = file ? formatSize(file.size) : "";
    head.append(name, size);
    const details = document.createElement("div");
    details.className = "upload-file-row-details";
    details.textContent =
      `${m.width}×${m.height} · ${m.frame_count.toLocaleString()} frames · ` +
      `${fps.toFixed(4)} fps · ${mins}:${secs.toString().padStart(2, "0")} · ` +
      `${formatBitrate(m.video_bitrate_bps)} · ${audio}`;
    row.append(head, details);
    return row;
  });
  listEl.replaceChildren(title, ...rows);
}

function updateAviInfo(meta: AviMetadata | null): void {
  const infoEl = document.getElementById("upload-file-info")!;
  const nameEl = document.getElementById("upload-file-name")!;
  const sizeEl = document.getElementById("upload-file-size")!;
  const gridEl = document.getElementById("upload-file-info-grid")!;

  const joined = state.aviMetas.length > 1;
  nameEl.textContent = joined
    ? `${state.aviFiles.length} AVI files joined in name order`
    : state.file?.name || "";
  sizeEl.textContent = joined
    ? `${formatSize(state.aviFiles.reduce((sum, f) => sum + f.size, 0))} total`
    : state.file
      ? formatSize(state.file.size)
      : "";
  updateAviFileList();

  // `ok` drives a ✓ (green) / ✗ (red) marker: the pre-transcode verdict for
  // the container type and each codec. `undefined` rows are plain details.
  const rows: { label: string; value: string; ok?: boolean }[] = [
    { label: "Type", value: meta ? "AVI" : "not an AVI", ok: !!meta },
  ];

  if (meta) {
    const fps = meta.fps_den > 0 ? meta.fps_num / meta.fps_den : 0;
    // Joined files may not share a framerate; their own frame counts/durations
    // add up to the real length.
    const duration = (state.aviMetas.length > 0 ? state.aviMetas : [meta]).reduce(
      (sum, m) => sum + (m.fps_num > 0 && m.fps_den > 0 ? m.frame_count / (m.fps_num / m.fps_den) : 0),
      0,
    );
    const mins = Math.floor(duration / 60);
    const secs = Math.floor(duration % 60);

    rows.push({ label: "Video codec", value: meta.is_zmbv ? "ZMBV" : "not ZMBV", ok: meta.is_zmbv });
    // Once the AV1 encode has run, the resolution cell also reports what it
    // coded: a 2×-scaled capture is a native-resolution rendition.
    rows.push({
      label: "Resolution",
      value:
        state.av1Scale > 1 && state.av1Width > 0
          ? `${meta.width} × ${meta.height} <span class="upload-info-target">→ ` +
            `${state.av1Width} × ${state.av1Height} (${state.av1Scale}× integer scale)</span>`
          : `${meta.width} × ${meta.height}`,
    });
    rows.push({ label: "Frames", value: meta.frame_count.toLocaleString() });
    rows.push({ label: "Framerate", value: `${meta.fps_num}/${meta.fps_den} (${fps.toFixed(4)} fps)` });
    rows.push({ label: "Duration", value: `${mins}:${secs.toString().padStart(2, "0")}` });
    // The bitrate is what picks the media type, so name the pick right here.
    rows.push({
      label: "Video bitrate",
      value: `${formatBitrate(meta.video_bitrate_bps)} <span class="upload-info-target">${state.preferAv1 ? "AV1" : "ZMBC"}</span>`,
    });

    if (meta.has_audio) {
      const freq = meta.audio_sample_rate >= 1000
        ? `${(meta.audio_sample_rate / 1000).toFixed(1)} kHz`
        : `${meta.audio_sample_rate} Hz`;
      const chLabel = meta.audio_channels === 1 ? "Mono" : meta.audio_channels === 2 ? "Stereo" : `${meta.audio_channels} ch`;
      rows.push({ label: "Audio codec", value: `PCM · ${chLabel} · ${freq}`, ok: true });
    } else {
      rows.push({ label: "Audio", value: "No audio stream" });
    }

    rows.push({
      label: "Destination",
      value: state.preferAv1 ? "AV1 + Opus MKV (HQ)" : ".zmbc",
    });
  }

  gridEl.innerHTML = rows
    .map((r) => {
      const mark = r.ok === undefined
        ? ""
        : `<span class="upload-info-check ${r.ok ? "ok" : "fail"}" aria-hidden="true">${r.ok ? "✓" : "✗"}</span>`;
      return `
    <div class="upload-info-cell">
      <span class="upload-info-label">${r.label}</span>
      <span class="upload-info-value">${r.value}${mark}</span>
    </div>
  `;
    })
    .join("");

  // Rejections return before `updateUI()`, so reveal the panel here to show
  // the failing check instead of leaving the page silent.
  infoEl.hidden = false;
}

function updateAviSettings(show: boolean): void {
  const el = document.getElementById("upload-avi-settings")!;
  el.hidden = !show;
  if (show) updateTranscodeSettingsVisibility(document);

  // The retention row describes the capture on screen: what it adds to the
  // upload, and the user's choice carried over from the previous file.
  const keepRow = document.getElementById("upload-keep-source-row");
  const keepInput = document.getElementById("upload-keep-source") as HTMLInputElement | null;
  const keepSize = document.getElementById("upload-keep-source-size");
  const total = state.sourceFiles.reduce((n, f) => n + f.size, 0);
  if (keepRow) keepRow.hidden = total === 0;
  if (keepInput) keepInput.checked = state.keepSource;
  if (keepSize) keepSize.textContent = total > 0 ? formatSize(total) : "";
}

/**
 * Hide the transcode settings rows when the operator has forced settings.
 */
function updateTranscodeSettingsVisibility(root: Document | HTMLElement): void {
  const options = root.querySelector("#upload-avi-settings-options");
  if (!options) return;
  (options as HTMLElement).hidden = hasForcedTranscodeSettings();
}

/** Reflect the effective transcode settings onto the settings controls. */
function syncTranscodeControls(container: HTMLElement): void {
  const compToggle = container.querySelector("#upload-comp-toggle");
  compToggle?.querySelectorAll(".toggle-btn").forEach((btn) => {
    const val = parseInt((btn as HTMLElement).dataset.value || "0", 10);
    (btn as HTMLElement).classList.toggle("active", val === state.compressionMode);
  });

  const audioToggle = container.querySelector("#upload-audio-toggle");
  audioToggle?.querySelectorAll(".toggle-btn").forEach((btn) => {
    const val = (btn as HTMLElement).dataset.value === "opus" ? "opus" : "flac";
    (btn as HTMLElement).classList.toggle("active", val === state.audioCodec);
  });

  const zstdSlider = container.querySelector("#upload-zstd-level") as HTMLInputElement | null;
  const zstdVal = container.querySelector("#upload-zstd-level-val");
  if (zstdSlider) {
    zstdSlider.value = String(state.zstdLevel);
    zstdSlider.min = "1";
    zstdSlider.max = "22";
  }
  if (zstdVal) zstdVal.textContent = String(state.zstdLevel);

  const gopInput = container.querySelector("#upload-gop-size") as HTMLInputElement | null;
  if (gopInput) gopInput.value = String(state.gopSize);
  const flacSlider = container.querySelector("#upload-flac-level") as HTMLInputElement | null;
  const flacVal = container.querySelector("#upload-flac-level-val");
  if (flacSlider) flacSlider.value = String(state.flacLevel);
  if (flacVal) flacVal.textContent = String(state.flacLevel);
  const opusSlider = container.querySelector("#upload-opus-bitrate") as HTMLInputElement | null;
  const opusVal = container.querySelector("#upload-opus-bitrate-val");
  if (opusSlider) opusSlider.value = String(state.opusBitrate);
  if (opusVal) opusVal.textContent = `${state.opusBitrate} kbps`;
  const qSlider = container.querySelector("#upload-av1-quantizer") as HTMLInputElement | null;
  const qVal = container.querySelector("#upload-av1-quantizer-val");
  if (qSlider) qSlider.value = String(state.av1Quantizer);
  if (qVal) qVal.textContent = `q${state.av1Quantizer}`;
  const kfSlider = container.querySelector("#upload-av1-keyframe") as HTMLInputElement | null;
  const kfVal = container.querySelector("#upload-av1-keyframe-val");
  if (kfSlider) kfSlider.value = String(state.av1KeyframeSecs);
  if (kfVal) kfVal.textContent = `${state.av1KeyframeSecs} s`;
  const workersSlider = container.querySelector("#upload-av1-workers") as HTMLInputElement | null;
  const workersVal = container.querySelector("#upload-av1-workers-val");
  if (workersSlider) workersSlider.value = String(state.av1Workers);
  if (workersVal) workersVal.textContent = state.av1Workers > 0 ? String(state.av1Workers) : "Auto";
  updateAudioQualityUI(container);
}

function updateAudioQualityUI(root: ParentNode): void {
  const flacRow = root.querySelector("#upload-flac-level-row") as HTMLElement | null;
  // The Opus bitrate is shared by Opus .zmbc audio and every AV1 rendition,
  // so it stays visible whichever .zmbc audio codec is selected.
  const isOpus = state.audioCodec === "opus";
  if (flacRow) flacRow.hidden = isOpus;
}

function updateCompressionUI(): void {
  const row = document.getElementById("upload-zstd-level-row")!;
  row.style.display = state.compressionMode === 1 ? "flex" : "none";
}

// ── Advanced GOP Info Panel ───────────────────────────────────────────

function showGopPanel(bytes: Uint8Array, fileSize?: number): void {
  const panel = document.getElementById("upload-gop-panel");
  const toggle = document.getElementById("upload-gop-toggle");
  const body = document.getElementById("upload-gop-body");
  const summary = document.getElementById("upload-gop-toggle-summary");
  if (!panel || !toggle || !body || !summary) return;

  const stats = parseGopStats(bytes, fileSize);
  if (!stats || stats.gops.length <= 1) return;

  panel.hidden = false;
  summary.textContent = `${stats.totalGops} GOPs · ${stats.totalFrames} frames`;

  // Toggle collapse
  const icon = toggle.querySelector(".gop-info-toggle-icon")!;
  let expanded = false;
  toggle.setAttribute("aria-expanded", "false");
  toggle.onclick = () => {
    expanded = !expanded;
    body.hidden = !expanded;
    icon.textContent = expanded ? "▾" : "▸";
    toggle.setAttribute("aria-expanded", String(expanded));
    if (expanded) {
      renderGopChart(stats);
      renderGopTable(stats);
    }
  };
}

function renderGopChart(stats: GopStatsResult): void {
  const canvas = document.getElementById("upload-gop-chart") as HTMLCanvasElement | null;
  if (!canvas) return;

  const dpr = window.devicePixelRatio || 1;
  const width = canvas.parentElement!.clientWidth;
  const barH = 6;
  const rowH = barH + 2;
  const pad = { top: 8, right: 8, bottom: 20, left: 50 };
  const height = pad.top + stats.gops.length * rowH + pad.bottom;

  canvas.width = width * dpr;
  canvas.height = height * dpr;
  canvas.style.width = `${width}px`;
  canvas.style.height = `${height}px`;

  const ctx = canvas.getContext("2d")!;
  ctx.scale(dpr, dpr);

  // Background — use the page background colour for theme consistency
  ctx.fillStyle = getComputedStyle(document.body).getPropertyValue("--bg").trim() || "#d4d0c8";
  ctx.fillRect(0, 0, width, height);

  // Chart area
  const chartW = width - pad.left - pad.right;
  const sizes = stats.gops.map(g => g.chunkSize);
  const maxSize = Math.max(...sizes);

  // Find where pixel format changes
  const changeIdxs = new Set<number>();
  let prevPf = stats.gops[0]?.pixelFormat ?? stats.header.pixel_format;
  for (let i = 1; i < stats.gops.length; i++) {
    const pf = stats.gops[i].pixelFormat ?? stats.header.pixel_format;
    if (pf !== prevPf) { changeIdxs.add(i); prevPf = pf; }
  }

  // Bars
  for (let i = 0; i < stats.gops.length; i++) {
    const w = Math.max(1, (sizes[i] / maxSize) * chartW);
    const x = pad.left;
    const y = pad.top + i * rowH;

    const changed = changeIdxs.has(i);
    if (changed) {
      ctx.fillStyle = "rgba(240,200,60,0.3)";
      ctx.fillRect(pad.left, y - 1, chartW, rowH);
    }

    // Color by pixel format
    const pf = stats.gops[i].pixelFormat ?? stats.header.pixel_format;
    const colors: Record<number, string> = { 0x08: "#6abf69", 0x0F: "#4fc3f7", 0x10: "#4fc3f7", 0x18: "#ff8a65", 0x20: "#ba68c8" };
    ctx.fillStyle = changed ? "#f0c820" : (colors[pf] || "#888");
    ctx.fillRect(x, y, w, barH);
  }

  // X axis labels (every 5th GOP plus first/last)
  ctx.fillStyle = "#888";
  ctx.font = "9px monospace";
  ctx.textAlign = "center";
  const labelSet = new Set<number>();
  for (let i = 0; i < stats.gops.length; i += Math.max(1, Math.ceil(stats.gops.length / 12))) labelSet.add(i);
  labelSet.add(0);
  labelSet.add(stats.gops.length - 1);
  for (const i of labelSet) {
    const y = pad.top + i * rowH + barH / 2 + 3;
    ctx.fillText(`${i}`, pad.left - 6, y);
  }

  // Size labels
  ctx.textAlign = "left";
  ctx.fillStyle = "#aaa";
  ctx.font = "8px monospace";
  const labelEvery = Math.max(1, Math.ceil(stats.gops.length / 8));
  for (let i = 0; i < stats.gops.length; i += labelEvery) {
    const kb = (sizes[i] / 1024).toFixed(0);
    const w = (sizes[i] / maxSize) * chartW;
    ctx.fillText(`${kb} KB`, pad.left + w + 3, pad.top + i * rowH + barH - 1);
  }

  // Legend
  ctx.font = "9px monospace";
  const legend = [
    { color: "#f0c820", label: "format change" },
  ];
  let lx = pad.left;
  for (const l of legend) {
    ctx.fillStyle = l.color;
    ctx.fillRect(lx, height - 14, 10, 10);
    ctx.fillStyle = "#aaa";
    ctx.fillText(l.label, lx + 13, height - 5);
    lx += 100;
  }
}

function renderGopTable(stats: GopStatsResult): void {
  const tbody = document.getElementById("upload-gop-tbody");
  if (!tbody) return;

  let prevPf: number | null = null;
  let prevW: number | null = null;
  let prevH: number | null = null;

  tbody.innerHTML = stats.gops.map((g, i) => {
    const pf = g.pixelFormat ?? stats.header.pixel_format;
    const pfChanged = prevPf !== null && prevPf !== pf;
    const dimChanged = (prevW !== null && (prevW !== g.width || prevH !== g.height));
    const changed = pfChanged || dimChanged;

    // Capture the PREVIOUS values into locals BEFORE the prev* reassignment
    // below — otherwise both sides of the arrow render the current GOP's
    // values ("fmt: PAL8 → PAL8"). Change detection above reads the real
    // prev values, so only the message was wrong.
    const prevPfLabel = prevPf !== null ? gopPixelLabel(prevPf) : null;
    const prevDims = prevW !== null && prevH !== null ? `${prevW}×${prevH}` : null;

    prevPf = pf;
    prevW = g.width;
    prevH = g.height;

    const notes: string[] = [];
    if (pfChanged && prevPfLabel !== null) notes.push(`fmt: ${prevPfLabel} → ${gopPixelLabel(pf)}`);
    if (dimChanged && prevDims !== null) notes.push(`${prevDims} → ${g.width}×${g.height}`);
    if (g.framerateNum != null) notes.push(`${g.framerateNum}/${g.framerateDen} fps`);
    if (g.audioCodec != null && g.audioCodec !== 0) notes.push(`audio chg`);

    const rowClass = changed ? "gop-info-changed" : "";
    const sizeLabel = g.chunkSize >= 1048576
      ? `${(g.chunkSize / 1048576).toFixed(1)} MB`
      : `${(g.chunkSize / 1024).toFixed(0)} KB`;

    return `<tr class="${rowClass}">
      <td>${i}</td>
      <td>${sizeLabel}</td>
      <td>${g.frameCount}</td>
      <td>${g.width}×${g.height}</td>
      <td>${gopPixelLabel(pf)}</td>
      <td>${notes.join(" · ")}</td>
    </tr>`;
  }).join("");
}

// ── File Info Display ─────────────────────────────────────────────────

function updateFileInfo(): void {
  const infoEl = document.getElementById("upload-file-info")!;
  const nameEl = document.getElementById("upload-file-name")!;
  const sizeEl = document.getElementById("upload-file-size")!;
  const gridEl = document.getElementById("upload-file-info-grid")!;
  const fileListEl = document.getElementById("upload-file-list");
  if (fileListEl) {
    fileListEl.hidden = true;
    fileListEl.replaceChildren();
  }

  nameEl.textContent = state.file?.name || "";
  sizeEl.textContent = state.file ? formatSize(state.file.size) : "";

  const h = state.header;
  const rows: { label: string; value: string }[] = [];

  if (state.fileType === "mkv") {
    rows.push({ label: "Format", value: "Matroska — AV1 video + Opus audio" });
    rows.push({
      label: "Resolution",
      value:
        state.av1Width > 0
          ? `${state.av1Width} × ${state.av1Height}`
          : "Read by the server",
    });
    rows.push({ label: "Duration", value: "Read by the server" });
  }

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
  if (!state.file || !state.aviMeta || state.encoding || state.uploading) return;
  void doTranscode();
}

async function doTranscode(): Promise<void> {
  if (!state.file || !state.aviMeta || state.encoding || state.uploading) return;

  // Do not start encoding if the signed-in user is already rate-limited on
  // uploads — that way the tab learns before it spends time on the encode,
  // not after. AVI transcoding is an account action (a new catalog row + an
  // upload), so it uses the same `upload` quota as a direct `.zmbc` upload.
  const api = apiBase();
  if (api) {
    try {
      await checkUploadQuotaBeforeStarting(api);
    } catch (e) {
      state.encoding = false;
      state.encodeProgress = 0;
      state.result = "error";
      state.resultMessage = e instanceof Error ? e.message : "Transcode blocked by upload quota";
      showResult(false);
      return;
    }
  }

  const meta = state.aviMeta;
  // A silent AVI has no frames to hand `AudioEncoder`, so asking the worker for
  // Opus fails outright ("AVI carries no audio chunks"). The audio setting says
  // how a capture's audio is written, not whether audio exists: a silent source
  // is encoded with the no-audio path whatever the toggle says. The per-pass
  // readout hides its audio bar for the same reason.
  const hasAudio = meta.audio_channels > 0 && meta.audio_sample_rate > 0;
  const effectiveAudioCodec = hasAudio ? state.audioCodec : ("none" as const);
  const startTime = performance.now();
  const t = () => ((performance.now() - startTime) / 1000).toFixed(1);
  dbg(`[upload] [0.0s] Starting AVI transcode`, {
    file: state.file?.name,
    size: state.file ? `${(state.file.size / 1024 / 1024).toFixed(1)} MB` : "?",
    resolution: `${meta.width}×${meta.height}`,
    frames: meta.frame_count,
    fps: `${meta.fps_num}/${meta.fps_den}`,
    compression: state.compressionMode === 1 ? "zstd" : "zlib",
    zstdLevel: state.zstdLevel,
    gopSize: state.gopSize,
    audioCodec: state.audioCodec,
  });

  state.encoding = true;
  state.encodeProgress = 0;

  const settingsEl = document.getElementById("upload-avi-settings")!;
  const progressSection = document.getElementById("upload-progress-section")!;
  const actions = document.getElementById("upload-actions")!;
  const dropZone = document.getElementById("upload-drop-zone")!;
  const transcodeBtn = document.getElementById("upload-transcode-btn") as HTMLButtonElement;
  const changeBtn = document.getElementById("upload-change-btn") as HTMLButtonElement;

  settingsEl.hidden = true;
  progressSection.hidden = false;
  actions.hidden = true;
  dropZone.classList.add("uploading");
  transcodeBtn.disabled = true;
  changeBtn.disabled = true;

  const progressFill = document.getElementById("upload-progress-fill")!;
  const progressText = document.getElementById("upload-progress-text")!;
  const progressPct = document.getElementById("upload-progress-pct")!;
  const progressDetail = document.getElementById("upload-progress-detail")!;

  progressFill.classList.add("progress-indeterminate");
  progressFill.style.width = "30%";
  progressText.textContent = "Initializing encoder…";

  // Each joined file keeps its own framerate, so sum per-file durations
  // instead of dividing the combined frame count by the first file's fps.
  const seconds = (state.aviMetas.length > 1 ? state.aviMetas : [meta]).reduce(
    (sum, m) => sum + (m.fps_num > 0 && m.fps_den > 0 ? m.frame_count / (m.fps_num / m.fps_den) : 0),
    0,
  );
  const progressDetailBase = `${meta.frame_count.toLocaleString()} frames · ${seconds.toFixed(1)}s · ${meta.width}×${meta.height}`;
  progressDetail.textContent = progressDetailBase;

  dbg(`[upload] [${t()}s] Creating Web Worker…`);
  const worker = new Worker(
    new URL("./encode-worker.ts", import.meta.url),
    { type: "module" },
  );
  state.worker = worker;

  // Per-pass readouts (audio / video), shared with `#/encode`. They replace the
  // need to read a single blended number: the video pass is what takes the
  // minutes, and it now says so instead of hiding behind a bar the audio pass
  // had already filled to the half.
  const streamCodes = {
    audioCodec: effectiveAudioCodec,
    compression: state.compressionMode === 1 ? ("zstd" as const) : ("zlib" as const),
  };
  paintStreamProgress("upload-stream", initialStreamView(streamCodes));

  let _progressStartLogged = false;
  let _lastLoggedPct = -1;
  encodeEta.reset();
  state.encodeStartedAt = performance.now();

  worker.onmessage = (e) => {
    const msg = e.data;
    switch (msg.type) {
      case "progress":
        if (!_progressStartLogged) {
          _progressStartLogged = true;
          dbg(`[upload] [${t()}s] First progress message received from worker: ${Math.round(msg.progress * 100)}%`);
        }
        const streams = streamProgressFor(msg as EncodeProgressMessage, {
          ...streamCodes,
          av1: msg.phase === "av1",
          wasmAv1: msg.phase === "av1" && state.preferWasmAv1,
        });
        paintStreamProgress("upload-stream", streams);

        // Keyframe pre-pass: the capture is scanned for an integer scale
        // before AV1 starts, so there is no encode rate for the ETA yet.
        if (msg.phase === "scan") {
          state.encodeProgress = msg.progress;
          progressFill.classList.add("progress-indeterminate");
          progressFill.style.width = "30%";
          progressPct.textContent = `${Math.max(0, Math.round(msg.progress * 100))}%`;
          progressText.textContent = streams.text;
          progressDetail.textContent = `${progressDetailBase} · scanning keyframes for an integer downscale`;
          break;
        }

        progressFill.classList.remove("progress-indeterminate");
        // The encoder fires an immediate pre-work tick (cb(0.01) → 1%) before
        // any encoding, so the bar leaves 0% instantly; the indeterminate
        // pulse (which animates ~10–60%) then shrinks to that 1% — the CSS
        // width transition smooths the jump. Subsequent ticks are per sealed
        // GOP. Clamp at 0 defensively.
        const pct = Math.max(0, Math.round(msg.progress * 100));
        state.encodeProgress = msg.progress;
        progressFill.style.width = `${pct}%`;
        progressPct.textContent = `${pct}%`;
        const eta = encodeEta.text(msg.progress);
        progressText.textContent = streams.text + (eta ? ` · ${eta}` : "");
        if (msg.phase === "av1" && state.preferWasmAv1) {
          progressDetail.textContent = `${progressDetailBase} · encoding 10-bit 4:4:4 AV1 at ${AV1_BITRATE_KBPS / 1000} Mbps mean / ${AV1_MAX_BITRATE_KBPS / 1000} Mbps peak with the bundled WASM rav1e encoder on the CPU — a long capture takes a while.`;
        }
        // Log at milestones (every 10% plus first/last)
        if (pct >= _lastLoggedPct + 10 || pct === 0 || pct === 100) {
          _lastLoggedPct = pct - (pct % 10);
          dbg(`[upload] [${t()}s] Transcode progress: ${pct}%`);
        }
        break;

      case "result":
        const resultKb = msg.zmbcBytes ? (msg.zmbcBytes.length / 1024).toFixed(0) : "?";
        const gridKb = msg.thumbgridBytes ? (msg.thumbgridBytes.length / 1024).toFixed(0) : "?";
        dbg(`[upload] [${t()}s] Transcode result received — ${(msg.zmbcBytes?.length || 0).toLocaleString()} bytes (${resultKb} KB)${gridKb !== "?" ? `, thumbgrid ${gridKb} KB` : ""}`);
        finishAviTranscode(
          msg.zmbcBytes as Uint8Array,
          msg.thumbgridBytes as Uint8Array | null,
          msg.posterBytes as Uint8Array | null,
          msg.overBudget === true,
          Number(msg.budgetBytes ?? 0),
        );
        break;

      case "av1Result":
        dbg(
          `[upload] [${t()}s] AV1 ${msg.forced ? "rendition" : "rendition (over budget)"} encoded — ` +
            `${msg.mkvBytes?.length ?? 0} bytes` +
            (msg.forced ? "" : ` from a ${msg.zmbcSize} byte .zmbc (budget ${msg.budgetBytes})`),
        );
        finishAv1Encode(
          msg.mkvBytes as Uint8Array,
          msg.thumbgridBytes as Uint8Array | null,
          msg.posterBytes as Uint8Array | null,
          Number(msg.gopCount ?? 0),
          Number(msg.zmbcSize ?? 0),
          Number(msg.budgetBytes ?? 0),
          Number(msg.durationMs ?? 0),
          msg.forced === true,
          msg.chroma420 === true,
          (msg.gops as ReportGop[] | undefined) ?? [],
          (msg.detectedScales as number[] | undefined) ?? [],
          Number(msg.width ?? 0),
          Number(msg.height ?? 0),
        );
        break;

      case "av1Error":
        // Non-fatal: the worker still posts the `.zmbc` result afterwards.
        dbg(`[upload] [${t()}s] AV1 encode failed: ${msg.message}`);
        break;

      case "error":
        console.error(`[upload] [${t()}s] Transcode error from worker:`, msg.message);
        failAviTranscode(msg.message);
        break;
    }
  };

  worker.onerror = (err) => {
    console.error(`[upload] [${t()}s] Worker error event:`, err.message || "Unknown");
    failAviTranscode(err.message || "Worker error");
  };

  worker.onmessageerror = (err) => {
    console.error(`[upload] [${t()}s] Worker messageerror:`, err);
  };

  progressText.textContent = "Encoding…";

  // Read the AVI now, straight into the buffer that is handed to the worker.
  let aviBytes: Uint8Array;
  let aviFiles: Uint8Array[] | undefined;
  try {
    if (state.aviFiles.length > 1) {
      aviFiles = [];
      for (const f of state.aviFiles) aviFiles.push(new Uint8Array(await f.arrayBuffer()));
      aviBytes = aviFiles[0];
    } else {
      aviBytes = new Uint8Array(await state.file!.arrayBuffer());
    }
  } catch (e: any) {
    console.error("[upload] Could not read the AVI for transcode:", e?.message ?? e);
    failAviTranscode(`Could not read ${state.file?.name ?? "the file"}: ${e?.message ?? e}`);
    return;
  }
  dbg(`[upload] [${t()}s] Posting message to worker (aviBytes=${aviBytes.length.toLocaleString()} bytes, compressionMode=${state.compressionMode}, zstdLevel=${state.zstdLevel}, gopSize=${state.gopSize})`);

  // Transfer the buffer instead of letting postMessage structured-clone it: a
  // clone doubles a multi-hundred-MB AVI on the heap for no reason, since the
  // main thread has no further use for these bytes. The result already comes
  // back transferred; this makes the input match.
  worker.postMessage(
    {
      type: "encode",
      aviBytes: aviFiles ? undefined : aviBytes,
      aviFiles,
      compressionMode: state.compressionMode,
      zstdLevel: state.zstdLevel,
      gopSize: state.gopSize,
      audioCodec: hasAudio ? audioCodecMode(state.audioCodec) : 0,
      audioChannels: meta.audio_channels,
      audioSampleRate: meta.audio_sample_rate,
      flacLevel: state.flacLevel,
      opusBitrate: state.opusBitrate,
      // AV1 quality: the same values drive a forced high-bitrate rendition
      // and the over-budget fallback.
      av1Quantizer: state.av1Quantizer,
      av1KeyframeSecs: state.av1KeyframeSecs,
      av1Workers: state.av1Workers,
      // Over this, the worker encodes the AV1 rendition instead of shipping
      // an unservable .zmbc (see `media-base.ts: av1BudgetBytes`). 0 disables
      // the switch entirely — the worker only replaces a `.zmbc` when the
      // budget is positive — which is what happens when the deployment has
      // not opted into browser AV1 encoding.
      av1BudgetBytes: av1EncodeEnabled() ? av1BudgetBytes() : 0,
      // Probe-time media type: high-bitrate input → HQ AV1 up front, no
      // `.zmbc` pass (encode worker Phase 0).
      preferAv1: state.preferAv1,
      // No 4:4:4 support in this browser's WebCodecs encoder: the encode
      // worker uses the bundled rav1e wasm encoder.
      preferWasmAv1: state.preferWasmAv1,
    },
    { transfer: (aviFiles ?? [aviBytes]).map((b) => b.buffer as ArrayBuffer) },
  );

  dbg(`[upload] [${t()}s] Worker posted — waiting for response…`);
}

function finishAviTranscode(
  zmbcBytes: Uint8Array,
  thumbgridBytes?: Uint8Array | null,
  posterBytes?: Uint8Array | null,
  overBudget = false,
  budgetBytes = 0,
): void {
  state.worker?.terminate();
  state.worker = null;
  state.encoding = false;
  state.encodeElapsedMs =
    state.encodeStartedAt !== null ? performance.now() - state.encodeStartedAt : null;
  state.encodeStartedAt = null;
  state.encodedZmbcBytes = zmbcBytes;

  const kbSize = (zmbcBytes.length / 1024).toFixed(0);
  dbg(`[upload] Transcode complete: ${kbSize} KB`);

  // Check if user navigated away
  const container = document.querySelector(".upload-page");
  const abortSignal = (container as any)?.__uploadAbort?.signal;
  if (abortSignal?.aborted) return;

  const progressFill = document.getElementById("upload-progress-fill");
  const progressText = document.getElementById("upload-progress-text");
  const progressPct = document.getElementById("upload-progress-pct");

  if (!progressFill || !progressText || !progressPct) return;

  progressFill.classList.remove("progress-indeterminate");
  progressFill.style.width = "100%";
  progressPct.textContent = "100%";
  progressText.textContent = "Transcode complete!";

  // Both passes finished: the readouts have said everything they can.
  hideStreamProgress("upload-stream");

  const baseName = (state.file?.name || "untitled").replace(/\.avi$/i, "");
  const zmbcFileName = `${baseName}.zmbc`;

  // Replace state with the encoded .zmbc
  state.fileType = "zmbc";
  state.bytes = zmbcBytes;
  state.file = new File([zmbcBytes as BlobPart], zmbcFileName, { type: "application/octet-stream" });

  // Client thumbgrid: the encode worker rendered the real-AVIF per-GOP
  // contact sheet (Rust ravif — no canvas-AVIF dependency) before posting
  // the result, so the upload ships it alongside the .zmbc and the studio
  // (metadata page) has thumbnails the moment it loads — no server-side
  // wait. Best-effort: a missing grid leaves the card without a thumbnail until one is rendered.
  if (thumbgridBytes && thumbgridBytes.length > 0) {
    state.thumbgridAvif = new Blob([thumbgridBytes as BlobPart], { type: "image/avif" });
  }
  if (posterBytes && posterBytes.length > 0) {
    state.posterAvif = new Blob([posterBytes as BlobPart], { type: "image/avif" });
  }

  // Re-read the header from the encoded bytes (pure TS, head only — the
  // whole .zmbc is already resident in `state.bytes`, so this costs
  // nothing). Best-effort.
  try {
    if (!abortSignal?.aborted) {
      const head = new Uint8Array(
        zmbcBytes.buffer,
        zmbcBytes.byteOffset,
        Math.min(zmbcBytes.length, 44),
      );
      const header = parseZmbcHeader(head);
      if (header) {
        state.header = header;
        state.frameCount = header.frame_count;
      }
    }
  } catch {
    // Header re-read is best-effort
  }

  if (abortSignal?.aborted) return;
  if (!document.getElementById("upload-progress-section")) return;

  // Show the download result card (download-only mode)
  showTranscodeResult(zmbcBytes, zmbcFileName, abortSignal);

  // Over the served-size budget with no AV1 encoder to fall back to: say so
  // instead of letting the upload fail later at the Worker's size check.
  if (overBudget) {
    const statusEl = document.getElementById("upload-status");
    if (statusEl) {
      statusEl.textContent =
        `This capture encodes to ${formatSize(zmbcBytes.length)}, over the ` +
        `${formatSize(budgetBytes)} served-size budget — and this browser cannot encode AV1. ` +
        `Upload it anyway, or produce the AV1 + Opus rendition with the zmbc-encoder CLI.`;
      statusEl.className = "upload-status warn";
    }
  }
}

/**
 * The AV1 rendition replaced the `.zmbc`: the capture was over the budget and
 * the worker encoded an AV1 + Opus Matroska in the browser instead.
 *
 * The state becomes what an uploaded `.mkv` has (`fileType: "mkv"`, no `.zmbc`
 * bytes), plus the in-pass thumbgrid/poster the encoder captured and its
 * `gopCount`. `uploadMkvViaWorker`/`uploadToS3` stage those sidecars, and the
 * Worker catalogs the rendition (the grid's presence is the "browser-produced,
 * catalog it" signal).
 */
function finishAv1Encode(
  mkvBytes: Uint8Array,
  thumbgridBytes: Uint8Array | null,
  posterBytes: Uint8Array | null,
  gopCount: number,
  zmbcSize: number,
  budgetBytes: number,
  durationMs: number,
  forced = false,
  chroma420 = false,
  gops: ReportGop[] = [],
  detectedScales: number[] = [],
  codedWidth = 0,
  codedHeight = 0,
): void {
  state.worker?.terminate();
  state.worker = null;
  state.encoding = false;
  state.encodeElapsedMs =
    state.encodeStartedAt !== null ? performance.now() - state.encodeStartedAt : null;
  state.encodeStartedAt = null;
  state.encodeProgress = 1;

  const progressSection = document.getElementById("upload-progress-section");
  if (progressSection) progressSection.hidden = true;

  const baseName = (state.file?.name || "untitled").replace(/\.avi$/i, "");
  const mkvFileName = `${baseName}.mkv`;

  state.fileType = "mkv";
  state.bytes = null;
  state.header = null;
  state.frameCount = 0;
  state.encodedZmbcBytes = null;
  state.mkvInfo = null;
  // The encoder captured the grid from the keyframes it was already handed
  // (no second pass, no `.zmbc`), so the rendition ships its own AVIF grid +
  // poster for the browse card. Best-effort: without a grid the rendition is
  // still catalogued, just with no thumbnail.
  state.gopCount = gopCount;
  // Per-cluster analysis for the encoding report (see `encoding-report.ts`).
  state.av1Gops = gops;
  state.av1Chroma = chroma420
    ? "4:2:0 (8-bit)"
    : state.preferWasmAv1
      ? "4:4:4 (10-bit)"
      : "4:4:4 (8-bit)";
  // One uniform integer scale across every source file, or nothing to report
  // (a joined upload whose files were captured at different scales is still
  // coded correctly — each file keeps its own base — but its resolution cell
  // shows the coded size only).
  state.av1Scale =
    detectedScales.length > 0 &&
    detectedScales.every((s) => s > 1 && s === detectedScales[0])
      ? detectedScales[0]
      : 0;
  state.av1Width = codedWidth;
  state.av1Height = codedHeight;
  state.thumbgridAvif =
    thumbgridBytes && thumbgridBytes.length > 0
      ? new Blob([thumbgridBytes as BlobPart], { type: "image/avif" })
      : null;
  state.posterAvif =
    posterBytes && posterBytes.length > 0
      ? new Blob([posterBytes as BlobPart], { type: "image/avif" })
      : null;
  state.file = new File([mkvBytes as BlobPart], mkvFileName, { type: "video/x-matroska" });

  updateFileInfo();
  updateAviSettings(false);
  updateAv1Note(false);
  // The resolution cell reports what was coded, so it has to be redrawn once
  // the keyframe scan has decided (it is drawn at probe time without it).
  if (state.aviMeta) updateAviInfo(state.aviMeta);
  const note = document.getElementById("upload-mkv-note");
  if (note) note.hidden = false;
  showMetaSection();
  prefillMetaTitle(mkvFileName);
  updateUI();
  // The rendition is `state.file`, so it can be saved before it is uploaded.
  showAv1DownloadResult(mkvBytes, mkvFileName, durationMs);

  const statusEl = document.getElementById("upload-status");
  if (statusEl) {
    statusEl.textContent = forced
      ? `Encoded as HQ AV1 + Opus MKV (${formatSize(mkvBytes.length)}) — the source ` +
        `bitrate is above the lossless .zmbc threshold, where .zmbc is sub-optimal. Ready to upload.`
      : `This capture's .zmbc would be ${formatSize(zmbcSize)}, over the ${formatSize(budgetBytes)} ` +
        `budget — encoded as AV1 + Opus MKV (${formatSize(mkvBytes.length)}). Ready to upload.`;
    if (state.av1Scale > 1) {
      statusEl.textContent +=
        ` Detected a ${state.av1Scale}× integer scale, so it is coded at ` +
        `${state.av1Width}×${state.av1Height} instead of the capture's own size.`;
    }
    if (chroma420) {
      statusEl.textContent +=
        " Note: this browser only encodes 4:2:0 AV1, which blurs single-pixel colour detail — use Chrome for near-lossless.";
    }
    if (state.preferWasmAv1) {
      statusEl.textContent += " Encoded with the bundled WASM AV1 encoder.";
    }
    statusEl.className = "upload-status ready";
  }

  dbg(
    forced
      ? `[upload] AV1 rendition ready: ${mkvFileName} — ${formatSize(mkvBytes.length)} ` +
          `(high-bitrate source, ${Math.round(durationMs)} ms)`
      : `[upload] AV1 rendition ready: ${mkvFileName} — ${formatSize(mkvBytes.length)} ` +
          `(from a ${formatSize(zmbcSize)} .zmbc, ${Math.round(durationMs)} ms)`,
  );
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
  // A finished upload stays finished: re-sending the same file would publish
  // a second copy under a new key. "Upload another" resets the page.
  if (!state.file || state.uploading || state.result === "done") return;

  // An upload is an account action: the Worker authorises the presign and
  // owns the catalog row.
  const uploadContent = document.getElementById("upload-content")!;
  if (!(await requireAuth(uploadContent, "upload videos"))) return;

  state.uploading = true;
  state.progress = 0;
  state.result = "idle";

  const progressSection = document.getElementById("upload-progress-section")!;
  const resultSection = document.getElementById("upload-result-section")!;
  const dropZone = document.getElementById("upload-drop-zone")!;
  const startBtn = document.getElementById("upload-start-btn") as HTMLButtonElement;
  const changeBtn = document.getElementById("upload-change-btn") as HTMLButtonElement;

  dropZone.classList.add("uploading");
  startBtn.disabled = true;
  changeBtn.disabled = true;
  progressSection.hidden = false;
  resultSection.hidden = true;

  try {
    // The Worker is the only API, in production and in local development
    // (there the presigned PUT targets the dev stack's own bucket, see
    // worker-ts/src/s3.ts): presign, PUT, upload-complete. upload-complete
    // writes the catalog row, which is what makes the video appear in browse.
    await uploadViaWorker(apiBase());

    state.result = "done";
    showResult(true);
  } catch (e: any) {
    state.result = "error";
    state.resultMessage = e.message || "Upload failed";
    showResult(false);
  } finally {
    state.uploading = false;
    dropZone.classList.remove("uploading");
    startBtn.disabled = state.result === "done";
    changeBtn.disabled = false;
    // Hide the action bar once published, so the only way on is the result card.
    document.getElementById("upload-actions")!.hidden = state.result === "done";
  }
}

// ── S3 Upload (Presigned POST) ────────────────────────────────────────

/** The host (with port) an absolute URL points at, for error messages. */
function urlHost(url: string): string {
  try {
    return new URL(url, location.href).host;
  } catch {
    return url;
  }
}

/** POST JSON to a Worker endpoint with the session cookie; throws on
 *  non-2xx.
 *
 *  A fetch rejection is reported as its own failure, naming the API host:
 *  "Failed to fetch" says nothing about which of the page's several hosts did
 *  not answer, and the storage host is a different origin from this one. */
/** `timeoutMs` defaults to the presign budget; `upload-complete` passes its
 *  own, because that call copies the video instead of minting a URL. */
async function workerPost<T>(
  url: string,
  body: unknown,
  timeoutMs = TIMEOUT_S3_PRESIGNED,
): Promise<T> {
  const path = new URL(url, location.href).pathname;
  let resp: Response;
  try {
    resp = await apiFetch(url, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(timeoutMs),
    });
  } catch (e: any) {
    const timedOut = e?.name === "TimeoutError" || e?.name === "AbortError";
    throw new Error(
      timedOut
        ? `${path} timed out — the API did not answer in time.`
        : `${path} got no response from the API at ${urlHost(url)} ` +
          `(offline, or the API is blocking this page's origin).`,
    );
  }
  const data = await resp.json().catch(() => ({}));
  if (!resp.ok) {
    throw new Error(`${path} failed (HTTP ${resp.status}): ${data.error || ""}`);
  }
  return data as T;
}

/**
 * The presigned PUT got no HTTP response at all (`xhr.onerror`, status 0).
 *
 * A hostname that does not resolve, a closed port and a CORS refusal are all
 * indistinguishable here — and all of them used to read as "network error",
 * which points at the viewer's connection. Name the storage host instead: the
 * presign call has just answered on the API's origin, so this host is the only
 * link in the chain that can be wrong (a `PUBLIC_HOST` that resolves nowhere
 * the browser runs, a bucket endpoint the browser cannot reach).
 */
function storageUnreachable(url: string): Error {
  return new Error(
    `No response from the storage host ${urlHost(url)} — the presigned upload ` +
      `URL could not be reached from this browser: the host does not resolve ` +
      `here, refuses the connection, or does not allow this page's origin. ` +
      `Nothing was published.`,
  );
}

/** PUT a blob to a presigned R2 URL, reporting upload progress (0–1). */
function putPresigned(
  url: string,
  headers: Record<string, string>,
  body: Blob,
  onProgress?: (f: number) => void,
): Promise<void> {
  const host = urlHost(url);
  return new Promise<void>((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open("PUT", url, true);
    for (const [k, v] of Object.entries(headers)) xhr.setRequestHeader(k, v);
    if (onProgress) {
      xhr.upload.onprogress = (e) => { if (e.lengthComputable) onProgress(e.loaded / e.total); };
    }
    xhr.onload = () => {
      if (xhr.status >= 200 && xhr.status < 300) {
        resolve();
        return;
      }
      // The host answered and refused the bytes: its own verdict, not a
      // network failure (an expired or mis-signed URL lands here).
      const verdict = xhr.statusText ? `HTTP ${xhr.status} ${xhr.statusText}` : `HTTP ${xhr.status}`;
      reject(new Error(`The storage host ${host} rejected the upload (${verdict}).`));
    };
    xhr.onerror = () => reject(storageUnreachable(url));
    xhr.ontimeout = () => reject(new Error(`The upload to ${host} timed out.`));
    // No timeout: a 1 GiB upload on a slow link legitimately runs for an
    // hour; the presigned URL only bounds when the PUT may start.
    xhr.timeout = 0;
    xhr.send(body);
  });
}

interface PresignGrant {
  url: string;
  key: string;
  headers: Record<string, string>;
}

// ── Encoding report (.report.json sidecar) ──────────────────────────────

/** The file(s) that were fed into the encoder, for the report's `source`. */
function reportSourceFiles(): ReportSourceFile[] {
  if (state.aviFiles.length > 0) {
    return state.aviFiles.map((f) => ({ name: f.name, size_bytes: f.size }));
  }
  const file = state.file;
  return file ? [{ name: file.name, size_bytes: file.size }] : [];
}

const reportKbps = (bytes: number, durationMs: number | null): number | null =>
  durationMs && durationMs > 0 ? Math.round((bytes * 8) / durationMs) : null;

/** The zlib level `zmbc-encoder-wasm` always applies (`ZLIB_LEVEL` in
 *  `crates/zmbc-encoder-wasm/src/lib.rs`) — there is no UI control for it,
 *  but the report must still name the compression the file was given. */
const WEB_ZLIB_LEVEL = 6;

/** Provenance sent to `upload-complete`. The Worker sanitises it and stores
 *  it beside the catalog row; it never becomes an identity/catalog field. */
interface UploadSourceInfo {
  name: string;
  video_codec: string;
  audio_codec: string | null;
  size_bytes: number;
  bitrate_kbps: number | null;
}

/** The report's `source` in the shape `upload-complete` accepts. */
const uploadSourceInfo = (source: ReportSource): UploadSourceInfo => ({
  name: source.files.map((f) => f.name).join(", "),
  video_codec: source.video_codec,
  audio_codec: source.audio_codec,
  size_bytes: source.size_bytes,
  bitrate_kbps: source.bitrate_kbps,
});

/**
 * The report for a `.zmbc` upload: what it was made from, how it was
 * compressed, and one entry per GOP from the at-start index.
 *
 * `uploaded` is the object actually being delivered (after any META chunk was
 * stamped in), so `output.size_bytes` and the per-GOP shares describe the
 * file a reader will download. Best-effort: a failure just means no sidecar.
 */
async function buildZmbcReportBlob(
  uploaded: Blob,
  videoName: string,
): Promise<{ blob: Blob | null; source: UploadSourceInfo } | null> {
  try {
    const head = new Uint8Array(await uploaded.slice(0, ZMBC_HEAD_BYTES).arrayBuffer());
    const { header, gops } = analyseZmbcGops(head, uploaded.size);
    if (!header) return null;

    const fps = header.framerate_den > 0 ? header.framerate_num / header.framerate_den : null;
    const frameCount = header.frame_count || gops.reduce((n, g) => n + g.frames, 0);
    const durationMs = fps && frameCount > 0 ? (frameCount / fps) * 1000 : null;

    // Transcodes on this page came from AVI(s); a direct `.zmbc` upload was
    // encoded elsewhere, so this page can only describe the file itself.
    const fromAvi = state.aviMetas.length > 0;
    const first = state.aviMetas[0];
    const aviSeconds = state.aviMetas.reduce(
      (sum, m) =>
        sum + (m.fps_num > 0 && m.fps_den > 0 ? m.frame_count / (m.fps_num / m.fps_den) : 0),
      0,
    );
    const sourceBytes = fromAvi
      ? state.aviFiles.reduce((n, f) => n + f.size, 0)
      : state.file?.size ?? uploaded.size;
    const sourceDurationMs = fromAvi
      ? Math.round(aviSeconds * 1000)
      : durationMs === null
        ? null
        : Math.round(durationMs);
    const audioCodec = zmbcAudioLabel(header.audio_codec);
    const compression = compressionLabel(header.compression);

    // The level is known two ways: this page just encoded the file (the
    // settings in `state` — zstd has a slider, zlib is pinned), or the file
    // records it in its own META chunk. The wasm encoder stamps
    // `compression` / `compression_level` when it writes a `.zmbc`, so a
    // web-encoded file uploaded directly still traces the compression used.
    const selfReported = fromAvi ? [] : await readMetaPairs(uploaded);
    const videoLevel = fromAvi
      ? /zstd/i.test(compression)
        ? state.zstdLevel
        : WEB_ZLIB_LEVEL
      : stampedCompressionLevel(selfReported, compression);

    const source: ReportSource = fromAvi
      ? {
          kind: "avi",
          container: "AVI (ZMBV capture)",
          files: reportSourceFiles(),
          size_bytes: sourceBytes,
          video_codec: "zmbv",
          audio_codec: first?.has_audio ? "pcm_s16le" : null,
          width: Number(state.aviMeta?.width ?? first?.width ?? 0),
          height: Number(state.aviMeta?.height ?? first?.height ?? 0),
          pixel_format: null,
          framerate: `${first?.fps_num ?? 0}/${first?.fps_den ?? 1}`,
          framerate_value: first && first.fps_den > 0 ? first.fps_num / first.fps_den : null,
          frame_count: Number(state.aviMeta?.frame_count ?? 0),
          duration_ms: sourceDurationMs ?? 0,
          bitrate_kbps: reportKbps(sourceBytes, sourceDurationMs),
        }
      : {
          kind: "zmbc",
          container: "Zmbc/1",
          files: reportSourceFiles(),
          size_bytes: sourceBytes,
          video_codec: "zmbv",
          audio_codec: audioCodec,
          width: header.width,
          height: header.height,
          pixel_format: pixelFormatLabel(header.pixel_format),
          framerate: `${header.framerate_num}/${header.framerate_den}`,
          framerate_value: fps,
          frame_count: frameCount,
          duration_ms: sourceDurationMs ?? 0,
          bitrate_kbps: reportKbps(sourceBytes, sourceDurationMs),
        };

    const report = buildEncodingReport({
      source,
      encoding: {
        path: fromAvi ? "lossless-zmbc" : "passthrough",
        video: {
          codec: "zmbv",
          compression,
          compression_level: videoLevel,
          gop_size: fromAvi ? state.gopSize : null,
          quantizer: null,
          keyframe_interval_secs: null,
          bitrate_kbps: null,
          max_bitrate_kbps: null,
          encoder: fromAvi ? "browser (zmbc-encoder wasm)" : null,
          chroma: null,
          bit_depth: null,
          speed: null,
        },
        audio: audioCodec
          ? {
              codec: audioCodec,
              compression_level: fromAvi && /flac/i.test(audioCodec) ? state.flacLevel : null,
              bitrate_kbps: fromAvi && /opus/i.test(audioCodec) ? state.opusBitrate : null,
              channels: header.audio_channels || null,
              sample_rate_hz: header.audio_sample_rate || null,
            }
          : null,
        elapsed_ms: fromAvi ? state.encodeElapsedMs : null,
      },
      output: {
        name: videoName,
        media_type: "zmbc",
        container: "Zmbc/1",
        size_bytes: uploaded.size,
        duration_ms: sourceDurationMs,
        bitrate_kbps: reportKbps(uploaded.size, sourceDurationMs),
        gop_count: gops.length,
      },
      gops,
    });
    return { blob: encodingReportBlob(report), source: uploadSourceInfo(source) };
  } catch (e: any) {
    console.warn("[upload] Encoding report skipped:", e?.message ?? e);
    return null;
  }
}

/**
 * The report for an AV1 + Opus Matroska upload.
 *
 * A rendition this page encoded carries its per-cluster analysis
 * (`state.av1Gops`, walked by the encode worker) and the settings it was
 * encoded with; a `.mkv` dropped in from elsewhere gets the container header
 * only — its clusters are never read into memory.
 */
async function buildMkvReportBlob(
  file: File,
): Promise<{ blob: Blob | null; source: UploadSourceInfo } | null> {
  try {
    const head = new Uint8Array(await file.slice(0, MKV_HEAD_BYTES).arrayBuffer());
    const info = describeMkvHeader(parseMkvHeader(head, file.size));
    const gops = state.av1Gops;
    const encodedHere = state.gopCount > 0;
    const gopDurationMs = gops.reduce((n, g) => n + (g.duration_ms ?? 0), 0);
    const durationMs =
      info.durationMs ?? (gopDurationMs > 0 ? Math.round(gopDurationMs) : null);
    const fromAvi = state.aviMetas.length > 0;
    const first = state.aviMetas[0];
    const sourceBytes = fromAvi
      ? state.aviFiles.reduce((n, f) => n + f.size, 0)
      : file.size;
    const frameCount = gops.reduce((n, g) => n + g.frames, 0);

    const source: ReportSource = fromAvi
      ? {
          kind: "avi",
          container: "AVI (ZMBV capture)",
          files: reportSourceFiles(),
          size_bytes: sourceBytes,
          video_codec: "zmbv",
          audio_codec: first?.has_audio ? "pcm_s16le" : null,
          width: Number(state.aviMeta?.width ?? first?.width ?? 0),
          height: Number(state.aviMeta?.height ?? first?.height ?? 0),
          pixel_format: null,
          framerate: `${first?.fps_num ?? 0}/${first?.fps_den ?? 1}`,
          framerate_value: first && first.fps_den > 0 ? first.fps_num / first.fps_den : null,
          frame_count: Number(state.aviMeta?.frame_count ?? 0),
          duration_ms: Math.round(
            state.aviMetas.reduce(
              (sum, m) =>
                sum +
                (m.fps_num > 0 && m.fps_den > 0 ? m.frame_count / (m.fps_num / m.fps_den) : 0),
              0,
            ) * 1000,
          ),
          bitrate_kbps: reportKbps(sourceBytes, durationMs),
        }
      : {
          kind: "mkv",
          container: info.container,
          files: reportSourceFiles(),
          size_bytes: sourceBytes,
          video_codec: info.videoCodec ?? "av1",
          audio_codec: info.audioCodec,
          width: info.width ?? 0,
          height: info.height ?? 0,
          pixel_format: null,
          framerate: info.framerateValue
            ? `${info.framerateValue.toFixed(3)} fps`
            : "unknown",
          framerate_value: info.framerateValue,
          frame_count: frameCount,
          duration_ms: durationMs ?? 0,
          bitrate_kbps: reportKbps(sourceBytes, durationMs),
        };

    const report = buildEncodingReport({
      source,
      encoding: {
        path: encodedHere ? "av1-mkv" : "passthrough",
        video: {
          codec: info.videoCodec ?? "av1",
          compression: null,
          compression_level: null,
          gop_size: null,
          quantizer: encodedHere ? state.av1Quantizer : null,
          keyframe_interval_secs: encodedHere ? state.av1KeyframeSecs : null,
          bitrate_kbps: encodedHere && state.preferWasmAv1 ? AV1_BITRATE_KBPS : null,
          max_bitrate_kbps: encodedHere && state.preferWasmAv1 ? AV1_MAX_BITRATE_KBPS : null,
          encoder: encodedHere ? (state.preferWasmAv1 ? "rav1e (wasm)" : "WebCodecs") : null,
          chroma: encodedHere ? state.av1Chroma : null,
          bit_depth: encodedHere ? (state.preferWasmAv1 ? 10 : 8) : null,
          speed: encodedHere && state.preferWasmAv1 ? 6 : null,
        },
        audio: info.audioCodec
          ? {
              codec: info.audioCodec,
              compression_level: null,
              bitrate_kbps: encodedHere ? state.opusBitrate : null,
              channels: info.channels,
              sample_rate_hz: info.sampleRateHz,
            }
          : null,
        elapsed_ms: encodedHere ? state.encodeElapsedMs : null,
      },
      output: {
        name: file.name,
        media_type: "av1_mkv",
        container: info.container,
        size_bytes: file.size,
        duration_ms: durationMs,
        bitrate_kbps: reportKbps(file.size, durationMs),
        gop_count: gops.length,
      },
      gops,
    });
    return { blob: encodingReportBlob(report), source: uploadSourceInfo(source) };
  } catch (e: any) {
    console.warn("[upload] Encoding report skipped:", e?.message ?? e);
    return null;
  }
}

/**
 * Stage the report beside the (still-pending) video key. Like the thumbgrid,
 * it is best-effort: upload-complete publishes it when it is there and the
 * video is catalogued either way.
 */
async function putEncodingReport(api: string, videoKey: string, report: Blob | null): Promise<void> {
  if (!report) return;
  try {
    const g = await workerPost<PresignGrant>(`${api}/api/presign-upload`, {
      filename: videoKey,
      file_size: report.size,
      content_type: "application/json",
      kind: "report",
    });
    await putPresigned(g.url, g.headers, report);
    dbg(`[upload] Encoding report staged (${report.size} bytes JSON)`);
  } catch (e: any) {
    console.warn("[upload] Encoding report upload failed (non-fatal):", e.message);
  }
}

/**
 * Upload the original capture(s) beside the rendition — `<stem>-source.avi`
 * for a single `.avi`, one `<stem>-source-<n>.avi` per part for a joined
 * upload — so the video can be re-encoded later (a lower bitrate, a newer AV1
 * encoder) without asking the uploader for the file again.
 *
 * Runs BEFORE `upload-complete`, which is what publishes the staged copies.
 * The Worker derives the keys from the video key and the part numbers, so the
 * client never names an object; `part`/`parts` are only there to pick the
 * filename.
 *
 * Best-effort like the AVIF sidecars: the rendition is what the catalog
 * serves, so a refused or failed source PUT is reported and skipped rather
 * than failing the upload. The page says so afterwards, because the point of
 * keeping the source is being able to re-encode it.
 *
 * @returns How many parts were staged (0 when the user opted out of keeping it).
 */
async function putRetainedSources(
  api: string,
  videoKey: string,
  onProgress?: (fraction: number) => void,
): Promise<number> {
  const files = state.sourceFiles;
  if (!state.keepSource || files.length === 0) return 0;

  const total = files.reduce((n, f) => n + f.size, 0);
  let sent = 0;
  let staged = 0;
  for (let i = 0; i < files.length; i++) {
    const file = files[i];
    try {
      const g = await workerPost<PresignGrant>(`${api}/api/presign-upload`, {
        filename: videoKey,
        file_size: file.size,
        content_type: "video/x-msvideo",
        kind: "source",
        part: i + 1,
        parts: files.length,
      });
      const base = sent;
      await putPresigned(g.url, g.headers, file, (f) => {
        onProgress?.(total > 0 ? (base + f * file.size) / total : 1);
      });
      sent += file.size;
      staged++;
      dbg(`[upload] Retained source staged: ${g.key} (${formatSize(file.size)})`);
    } catch (e: any) {
      console.warn("[upload] Retained source upload failed (non-fatal):", e?.message ?? e);
      break;
    }
  }
  onProgress?.(1);
  state.sourceKept = staged;
  return staged;
}

/**
 * Worker upload of an AV1 `.mkv` rendition: rate-limit check → presign → PUT
 * the file as it is → PUT the in-pass thumbgrid/poster (when captured) →
 * upload-complete, which re-checks the container and — when a grid was staged
 * — writes the catalog row, exactly as the `.zmbc` path does.
 *
 * No META chunk is stamped (that writes into a `.zmbc`'s own chunk layout and
 * would corrupt a Matroska file), and no `.meta.json` follows: the catalog row
 * is built from the form metadata in `upload-complete`. The AVIF sidecars
 * attach to the `.mkv` key itself.
 *
 * The rate-check is on the presign request, before the browser commits to the
 * PUT, so we learn about a blown quota before the long upload starts rather
 * than being 429'd by upload-complete.
 */
async function uploadMkvViaWorker(api: string): Promise<void> {
  const file = state.file!;
  const meta = buildMetaPayload();
  const title = meta.title || file.name.replace(/\.mkv$/i, "").replace(/[-_]+/g, " ").trim() || "Untitled";

  await checkUploadQuotaBeforeStarting(api);
  updateProgress(0.05, "Requesting upload token…");
  const grant = await workerPost<PresignGrant>(`${api}/api/presign-upload`, {
    filename: sanitizeFilename(file.name),
    file_size: file.size,
    content_type: "video/x-matroska",
  });
  dbg(`[upload] Worker presign granted ${grant.key} (AV1 MKV rendition)`);

  uploadEta.reset();
  await putPresigned(grant.url, grant.headers, file, (f) => {
    const pct = 0.05 + f * 0.8; // 5%–85%
    const eta = uploadEta.text(f);
    updateProgress(
      pct,
      `Uploading AV1 MKV… ${Math.round(pct * 100)}%${eta ? ` · ${eta}` : ""}`,
    );
  });

  // The capture the rendition was encoded from, when the uploader kept it.
  // A dropped-in `.mkv` has no source, so there is nothing to send.
  if (state.keepSource && state.sourceFiles.length > 0) {
    updateProgress(0.86, "Uploading the original .avi…");
    await putRetainedSources(api, grant.key, (f) =>
      updateProgress(0.86 + f * 0.04, `Uploading the original .avi… ${Math.round(f * 100)}%`),
    );
  }

  // Stage the grid (+ poster) against the still-pending `.mkv` key. The
  // presence of `<stem>-thumbgrid.avif` gives the card its thumbnail —
  // best-effort, a failure here just leaves it without one.
  updateProgress(0.91, "Uploading thumbnails…");
  if (state.thumbgridAvif) {
    try {
      const g = await workerPost<PresignGrant>(`${api}/api/presign-upload`, {
        filename: grant.key,
        file_size: state.thumbgridAvif.size,
        content_type: "image/avif",
      });
      await putPresigned(g.url, g.headers, state.thumbgridAvif);
    } catch (e: any) {
      console.warn("[upload] AV1 thumbgrid upload failed (non-fatal):", e.message);
    }
  }
  if (state.posterAvif) {
    try {
      const p = await workerPost<PresignGrant>(`${api}/api/presign-upload`, {
        filename: grant.key,
        file_size: state.posterAvif.size,
        content_type: "image/avif",
        kind: "poster",
      });
      await putPresigned(p.url, p.headers, state.posterAvif);
    } catch (e: any) {
      console.warn("[upload] AV1 poster upload failed (non-fatal):", e.message);
    }
  }

  // The encoding report: what was encoded, how, and how it came out.
  updateProgress(0.92, "Uploading the encoding report…");
  const report = await buildMkvReportBlob(file);
  await putEncodingReport(api, grant.key, report?.blob ?? null);

  updateProgress(0.95, "Validating…");
  const result = await workerPost<Av1RenditionInfo & { key: string }>(
    `${api}/api/upload-complete`,
    {
      key: grant.key,
      title,
      groups: meta.groups,
      platforms: meta.platforms,
      type_: meta.type,
      release_date: meta.releaseDate,
      release_party: meta.releaseParty,
      compo: meta.compo,
      pouet_id: meta.pouet_id,
      visibility: meta.visibility,
      gop_count: state.gopCount,
      source: report?.source ?? null,
    },
    TIMEOUT_UPLOAD_COMPLETE,
  );
  state.mkvInfo = result;
  // Catalogued → the watch/studio links are live.
  state.mediaUrl = resolveLinkUrl(`/${grant.key}`);
  updateProgress(1.0, "Done!");
  showNotification(
    `✅ AV1 rendition uploaded — ${file.name} is in the catalog`,
  );
}

/**
 * Worker upload: rate-limit check → presign → PUT the .zmbc to R2 → PUT the
 * client thumbgrid (needs the still-pending grant) → upload-complete, which
 * validates the object server-side and writes the catalog row from the form
 * metadata.
 *
 * The rate check is on the presign request, before the browser commits to the
 * PUT, so we learn about a blown quota before the long upload starts rather
 * than being 429'd by upload-complete.
 */
async function uploadViaWorker(api: string): Promise<void> {
  // `uploadMkvViaWorker` runs the same pre-flight itself.
  if (state.fileType === "mkv") return uploadMkvViaWorker(api);

  await checkUploadQuotaBeforeStarting(api);

  const clientThumbgrid: Promise<Blob | null> = state.thumbgridAvif
    ? Promise.resolve(state.thumbgridAvif)
    : renderThumbgridForUpload().catch(() => null);
  const meta = buildMetaPayload();
  const body = await withMetaChunk(state.file!, metaEntriesFromPayload(meta));
  // Built while the video uploads: reading the index out of the (already in
  // memory) body costs a few milliseconds, not a round trip.
  const report = buildZmbcReportBlob(body, state.file!.name);

  updateProgress(0.05, "Requesting upload token…");
  const grant = await workerPost<PresignGrant>(`${api}/api/presign-upload`, {
    filename: sanitizeFilename(state.file!.name),
    file_size: body.size,
    content_type: "application/octet-stream",
  });
  dbg(`[upload] Worker presign granted ${grant.key}`);

  uploadEta.reset();
  await putPresigned(grant.url, grant.headers, body, (f) => {
    const pct = 0.05 + f * 0.8; // 5%–85%
    const eta = uploadEta.text(f);
    updateProgress(pct, `Uploading .zmbc… ${Math.round(pct * 100)}%${eta ? ` · ${eta}` : ""}`);
  });

  // The capture the `.zmbc` was encoded from, when the uploader kept it. A
  // dropped-in `.zmbc` has no source, so there is nothing to send.
  if (state.keepSource && state.sourceFiles.length > 0) {
    updateProgress(0.86, "Uploading the original .avi…");
    await putRetainedSources(api, grant.key, (f) =>
      updateProgress(0.86 + f * 0.04, `Uploading the original .avi… ${Math.round(f * 100)}%`),
    );
  }

  updateProgress(0.91, "Uploading thumbnails…");
  const grid = await clientThumbgrid;
  if (grid) {
    try {
      const g = await workerPost<PresignGrant>(`${api}/api/presign-upload`, {
        filename: grant.key,
        file_size: grid.size,
        content_type: "image/avif",
      });
      await putPresigned(g.url, g.headers, grid);
    } catch (e: any) {
      console.warn("[upload] Thumbgrid upload failed (non-fatal):", e.message);
    }
  }
  // The browse-card poster rides the same pending grant;
  // upload-complete publishes it next to the grid.
  const poster = state.posterAvif;
  if (poster) {
    try {
      const p = await workerPost<PresignGrant>(`${api}/api/presign-upload`, {
        filename: grant.key,
        file_size: poster.size,
        content_type: "image/avif",
        kind: "poster",
      });
      await putPresigned(p.url, p.headers, poster);
    } catch (e: any) {
      console.warn("[upload] Poster upload failed (non-fatal):", e.message);
    }
  }

  // The encoding report: what was encoded, how, and how it came out.
  updateProgress(0.92, "Uploading the encoding report…");
  const reportResult = await report;
  await putEncodingReport(api, grant.key, reportResult?.blob ?? null);

  updateProgress(0.95, "Validating…");
  await workerPost(`${api}/api/upload-complete`, {
    key: grant.key,
    title: meta.title,
    groups: meta.groups,
    platforms: meta.platforms,
    type_: meta.type,
    release_date: meta.releaseDate,
    release_party: meta.releaseParty,
    compo: meta.compo,
    pouet_id: meta.pouet_id,
    visibility: meta.visibility,
    source: reportResult?.source ?? null,
  }, TIMEOUT_UPLOAD_COMPLETE);

  state.mediaUrl = resolveLinkUrl(`/${grant.key}`);
  updateProgress(1.0, "Done!");
  showNotification(`✅ Uploaded — ${state.file!.name} sent to media server`);
}


/** "about 8 minutes" / "about an hour" from a `retry_after` in seconds. */
function describeWait(secs: number): string {
  if (!(secs > 0)) return "";
  if (secs < 90) return "a minute";
  const mins = Math.round(secs / 60);
  if (mins < 60) return `${mins} minutes`;
  const hours = Math.round(secs / 3600);
  return hours <= 1 ? "an hour" : `${hours} hours`;
}

/**
 * Ask the Worker, before any work starts, whether this user may upload at all.
 *
 * Encodes take minutes and uploads take as long as the file needs, so a blown
 * quota must be known up front: `doTranscode` runs this before the encoder is
 * created and both upload paths run it before the presigned PUT, and a
 * refusal stops the action with the reason on screen. The Worker's
 * `/api/auth/upload-ok` is read-only — it reports on the same hourly/daily
 * counters the presign call enforces without spending one.
 *
 * Only a real refusal (429) throws. A network blip, a dead session or a 5xx
 * must not block an upload the Worker would accept: `presign-upload` itself
 * is the enforcing check and it runs before a single byte is sent.
 *
 * Guests are skipped — they are refused by `requireAuth`, which says so.
 */
async function checkUploadQuotaBeforeStarting(api: string): Promise<void> {
  const user = await getCurrentUser();
  if (!user) return;

  let resp: Response;
  try {
    resp = await apiFetch(`${api}/api/auth/upload-ok`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ action: "upload" }),
      signal: AbortSignal.timeout(10_000),
    });
  } catch {
    return;
  }
  if (resp.status !== 429) return;

  const body = await resp.json().catch(() => ({} as Record<string, unknown>));
  const wait = describeWait(Number(body.retry_after));
  const which = body.limit === "day" ? "today's upload limit" : "this hour's upload limit";
  throw new Error(
    `You have reached ${which}.${wait ? ` It resets in about ${wait}.` : ""} Nothing was uploaded.`,
  );
}


// ── Toast Notification ────────────────────────────────────────────────

/** Deferred auto-search timer (see handleFile / showTranscodeResult). */
let _uploadAutoSearchTimer: ReturnType<typeof setTimeout> | null = null;

let _uploadToastTimer: ReturnType<typeof setTimeout> | null = null;

function showNotification(message: string): void {
  const toast = document.getElementById("upload-toast");
  if (!toast) return;

  if (_uploadToastTimer) {
    clearTimeout(_uploadToastTimer);
    _uploadToastTimer = null;
  }

  toast.classList.remove("toast-visible");
  toast.textContent = message;

  // Force reflow so the class removal takes effect before adding it back
  void toast.offsetWidth;

  toast.classList.add("toast-visible");

  _uploadToastTimer = setTimeout(() => {
    toast.classList.remove("toast-visible");
    _uploadToastTimer = null;
  }, 3500);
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

  // The upload has one rate; the per-pass transcode readouts do not describe it.
  hideStreamProgress("upload-stream");
}

// ── Result Display ─────────────────────────────────────────────────────

/**
 * The "and the original is kept" clause of a success card.
 *
 * Silent for a `.zmbc`/`.mkv` upload (there is no capture to keep) and for a
 * user who unticked the box; a source that was meant to be kept and was not
 * says so, because re-encoding later is the only reason it is uploaded.
 */
function sourceKeptNote(): string {
  const total = state.sourceFiles.length;
  if (total === 0) return "";
  if (state.sourceKept >= total) {
    return " The original .avi is stored beside it, so its encoding can be redone later.";
  }
  if (state.sourceKept > 0) {
    return ` ${state.sourceKept} of ${total} original .avi parts were stored beside it.`;
  }
  return state.keepSource ? " The original .avi could not be uploaded — only the video is stored." : "";
}

function showResult(success: boolean): void {
  // A catalogued upload must show up in browse now, not when the cached
  // listing expires.
  if (success) invalidateCatalog();
  const sourceNote = sourceKeptNote();
  const progressSection = document.getElementById("upload-progress-section")!;
  const resultSection = document.getElementById("upload-result-section")!;
  const resultCard = document.getElementById("upload-result-card")!;
  const resultIcon = document.getElementById("upload-result-icon")!;
  const resultTitle = document.getElementById("upload-result-title")!;
  const resultDetail = document.getElementById("upload-result-detail")!;
  const resultActions = document.getElementById("upload-result-actions")!;
  const errorActions = document.getElementById("upload-error-actions")!;

  setTimeout(() => {
    progressSection.hidden = true;
    resultSection.hidden = false;

    if (success && state.fileType === "mkv") {
      const info = state.mkvInfo;
      const dimensions = info && info.width ? `${info.width}×${info.height}` : "its declared geometry";
      const seconds = info && info.duration_ms ? `, ${(info.duration_ms / 1000).toFixed(1)}s` : "";
      resultCard.className = "upload-result-card success";
      resultIcon.textContent = "✓";
      resultIcon.className = "upload-result-icon success";
      resultTitle.textContent = "AV1 rendition uploaded!";
      resultDetail.innerHTML =
        `${escapeHtml(state.file?.name || "")} (AV1 video + Opus audio, ${dimensions}${seconds}) ` +
        `is in the catalog.${sourceNote}`;
      resultActions.hidden = false;
      errorActions.hidden = true;
      document.getElementById("upload-open-watch")!.hidden = false;
      document.getElementById("upload-open-studio")!.hidden = false;
    } else if (success) {
      resultCard.className = "upload-result-card success";
      resultIcon.textContent = "✓";
      resultIcon.className = "upload-result-icon success";
      resultTitle.textContent = "Upload complete!";
      resultDetail.innerHTML =
        `${escapeHtml(state.file?.name || "")} uploaded to media server.${sourceNote}`;
      resultActions.hidden = false;
      errorActions.hidden = true;
      // Undo the AV1 branch's link hiding (the same card is reused).
      document.getElementById("upload-open-watch")!.hidden = false;
      document.getElementById("upload-open-studio")!.hidden = false;
    } else {
      resultCard.className = "upload-result-card error";
      resultIcon.textContent = "✗";
      resultIcon.className = "upload-result-icon error";
      resultTitle.textContent = "Upload failed";
      resultDetail.textContent = state.resultMessage;
      resultActions.hidden = true;
      errorActions.hidden = false;
    }
  }, 300);
}

// ── UI Updates ─────────────────────────────────────────────────────────

function updateUI(): void {
  const fileInfo = document.getElementById("upload-file-info")!;
  const actions = document.getElementById("upload-actions")!;
  const startBtn = document.getElementById("upload-start-btn") as HTMLButtonElement;
  const saveBtn = document.getElementById("upload-save-btn") as HTMLButtonElement;
  const transcodeBtn = document.getElementById("upload-transcode-btn") as HTMLButtonElement;
  const dropZone = document.getElementById("upload-drop-zone")!;

  const hasFile = state.file !== null;
  fileInfo.hidden = !hasFile;
  dropZone.classList.toggle("has-file", hasFile);

  if (!hasFile) {
    actions.hidden = true;
    return;
  }

  // Show/hide appropriate action buttons based on file type
  const isAvi = state.fileType === "avi";
  const isZmbc = state.fileType === "zmbc";
  const isMkv = state.fileType === "mkv";

  // An `.mkv` rendition uploads (start), but there is no encoded `.zmbc` to
  // download (save) and nothing to transcode in the browser.
  startBtn.hidden = !(isZmbc || isMkv);
  saveBtn.hidden = !isZmbc;
  transcodeBtn.hidden = !isAvi || state.aviMeta === null;
  actions.hidden = state.result === "done" || (isAvi && state.aviMeta === null);

  startBtn.disabled = state.uploading || state.encoding || state.result === "done";
  saveBtn.disabled = state.uploading || state.encoding;
  // The input bitrate selected AV1 but this browser cannot encode it, and no
  // server-side encoder exists: there is nothing to run, so Transcode is off.
  const av1Blocked = state.preferAv1 && !state.av1EncodeSupported;
  transcodeBtn.disabled =
    state.uploading || state.encoding || !state.encoderWasmReady || state.aviMeta === null ||
    av1Blocked;

  updateCompressionUI();
}

// ── Pouët Apply (upload-specific) ─────────────────────────────────────

function applyUploadPouet(candidate: PouetCandidate): void {
  const m = candidate.meta;
  state.appliedPouetId = m.pouet_id;
  const getVal = (id: string): string =>
    (document.getElementById(id) as HTMLInputElement | HTMLSelectElement | null)?.value || "";

  const setVal = (id: string, val: string): void => {
    const el = document.getElementById(id) as HTMLInputElement | HTMLSelectElement | null;
    if (el) el.value = val;
  };

  setVal("meta-title", m.title || getVal("meta-title"));
  setVal("meta-type", m.type || getVal("meta-type"));
  setVal("meta-group", m.groups?.join(", ") || m.author || getVal("meta-group"));
  // A production can run on multiple platforms — prefill all of them.
  setVal("meta-platform", m.platforms?.join(", ") || getVal("meta-platform"));
  setVal("meta-release-date", m.release_date || getVal("meta-release-date"));
  setVal("meta-release-party", m.release_party || getVal("meta-release-party"));
  setVal("meta-compo", m.compo || getVal("meta-compo"));
  state.appliedRankStatus = m.rank_status ?? null;
  // A non-numeric pouët result (disqualified / n/a / not shown) has no rank
  // — leave the Rank field empty; the status rides in the payload instead.
  if (m.rank_status) {
    setVal("meta-ranked", "");
  } else if (m.ranked != null) {
    setVal("meta-ranked", String(m.ranked));
  }
  if (m.popularity != null) setVal("meta-popularity", String(m.popularity));

  document.getElementById("meta-title")?.scrollIntoView({ behavior: "smooth" });
  document.getElementById("meta-title")?.focus();
}

// ── Metadata Helpers ─────────────────────────────────────────────────

/** Clear all metadata form fields (production fields). */
function clearMetaForm(): void {
  const fields = [
    "meta-title",
    "meta-type",
    "meta-group",
    "meta-platform",
    "meta-visibility",
    "meta-release-date",
    "meta-release-party",
    "meta-compo",
    "meta-ranked",
    "meta-popularity",
    "pouet-search-input",
    "pouet-id-input",
  ] as const;
  for (const id of fields) {
    const el = document.getElementById(id) as HTMLInputElement | HTMLSelectElement | null;
    if (el) el.value = "";
  }
  const pouetStatus = document.getElementById("pouet-status");
  if (pouetStatus) pouetStatus.textContent = "";
  const pouetResults = document.getElementById("pouet-results");
  if (pouetResults) pouetResults.innerHTML = "";
  state.appliedPouetId = null;
  state.appliedRankStatus = null;
}

/** Show the metadata form and pre-fill title from filename. */
function showMetaSection(): void {
  const metaSection = document.getElementById("upload-meta-section");
  if (metaSection) metaSection.style.display = "block";
}

function autoSearchPouet(): void {
  const titleEl = document.getElementById("meta-title") as HTMLInputElement | null;
  if (!titleEl || !titleEl.value.trim()) return;
  const searchInput = document.getElementById("pouet-search-input") as HTMLInputElement | null;
  if (!searchInput) return;
  searchInput.value = titleEl.value.trim();
  state.pouet.search(searchInput.value);
}

function prefillMetaTitle(filename: string): void {
  const titleEl = document.getElementById("meta-title") as HTMLInputElement | null;
  if (!titleEl || titleEl.value) return; // Don't overwrite if already set
  const title = filename
    .replace(/\.(zmbc|avi)$/i, "")
    .replace(/[-_]+/g, " ")
    .replace(/\b\w/g, (c) => c.toUpperCase())
    .trim();
  titleEl.value = title;
}

/** Build .meta.json payload from the upload metadata form. */
function buildMetaPayload(): Record<string, unknown> {
  const getVal = (id: string): string =>
    (document.getElementById(id) as HTMLInputElement | HTMLSelectElement | null)?.value || "";

  const payload: Record<string, unknown> = {
    title: getVal("meta-title") || state.file?.name?.replace(/\.(zmbc|avi)$/i, "") || "Untitled",
  };

  const group = getVal("meta-group");
  if (group) {
    // Comma-separated in the UI; keep the legacy single `group` in sync
    // with the first entry for older consumers.
    const groups = group.split(",").map((g) => g.trim()).filter(Boolean);
    payload.groups = groups;
    payload.group = groups[0];
  }

  const platform = getVal("meta-platform");
  if (platform) {
    // Comma-separated in the UI; keep the legacy single `platform` in sync
    // with the first entry for older consumers.
    const platforms = platform.split(",").map((p) => p.trim()).filter(Boolean);
    payload.platforms = platforms;
    payload.platform = platforms[0];
  }

  const type = getVal("meta-type");
  if (type) payload.type = type;

  // Visibility
  const visSelect = document.getElementById("meta-visibility") as HTMLSelectElement | null;
  if (visSelect?.value) payload.visibility = visSelect.value;

  // Release details
  const releaseDate = getVal("meta-release-date");
  if (releaseDate) payload.releaseDate = releaseDate;

  const releaseParty = getVal("meta-release-party");
  if (releaseParty) payload.releaseParty = releaseParty;

  const compo = getVal("meta-compo");
  if (compo) payload.compo = compo;

  const ranked = getVal("meta-ranked");
  if (ranked) {
    payload.ranked = parseInt(ranked, 10);
  } else if (state.appliedRankStatus) {
    // No numeric rank: carry the pouët compo-result status (disqualified /
    // n/a / not shown) unless the user typed a real rank above.
    payload.rankStatus = state.appliedRankStatus;
  }

  const popularity = getVal("meta-popularity");
  if (popularity) payload.popularity = parseFloat(popularity);

  // Pouët ID from state (set by applyPouetCandidate)
  if (state.appliedPouetId != null) {
    payload.pouet_id = state.appliedPouetId;
  }

  // Uploader attribution: the signed-in user's display name.
  if (state.uploader) payload.uploader = state.uploader;

  return payload;
}

/** Files above this size skip client-side thumbgrid rendering for DIRECT
 *  `.zmbc` uploads — the whole file would have to be read into memory (and
 *  then into wasm) to decode its sampled keyframes, which the upload page
 *  otherwise deliberately avoids for multi-GB files (it streams the upload
 *  body and reads only an 8 MiB head). No grid is staged
 *  in that case. Realistic captures are far under this. */
const DIRECT_THUMBGRID_MAX_BYTES = 1024 * 1024 * 1024; // 1 GiB

/**
 * Render the per-GOP AVIF thumbgrid for a DIRECT `.zmbc` upload (no
 * transcode step) in a one-off encode worker — the same Rust
 * `render_zmbc_thumbgrid` (ravif) the transcode flow uses, so the grid is
 * real AVIF in every browser (no canvas-AVIF dependency) and never blocks
 * the main thread. Runs while the .zmbc POST is in flight (see
 * `uploadToS3`).
 *
 * Returns the AVIF blob, or null when the file is too large, generation
 * fails, or the page is torn down — the card then has no grid until one is
 * rendered.
 */
async function renderThumbgridForUpload(): Promise<Blob | null> {
  const file = state.file;
  if (!file || file.size > DIRECT_THUMBGRID_MAX_BYTES) {
    dbg(
      `[upload] Thumbgrid: skipping the client render (${file ? `${(file.size / 1024 / 1024).toFixed(0)} MB exceeds the 1 GiB direct-render cap` : "no file"}) — the relay renders the grid server-side`,
    );
    return null;
  }

  const abortSignal = (
    document.querySelector(".upload-page") as any
  )?.__uploadAbort?.signal as AbortSignal | undefined;
  if (abortSignal?.aborted) return null;

  let bytes: Uint8Array;
  try {
    bytes = new Uint8Array(await file.arrayBuffer());
  } catch (e: any) {
    console.warn(
      "[upload] Direct-upload thumbgrid read failed (non-fatal):",
      e?.message ?? e,
    );
    return null;
  }

  const worker = new Worker(
    new URL("./encode-worker.ts", import.meta.url),
    { type: "module" },
  );
  dbg(
    `[upload] Thumbgrid: rendering the per-GOP AVIF grid in a one-off worker (${(file.size / 1024 / 1024).toFixed(1)} MB .zmbc) while the upload is in flight`,
  );

  return new Promise<Blob | null>((resolve) => {
    let settled = false;
    const finish = (blob: Blob | null) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      abortSignal?.removeEventListener("abort", onAbort);
      worker.terminate();
      resolve(blob);
    };
    const onAbort = () => finish(null);
    abortSignal?.addEventListener("abort", onAbort, { once: true });

    // 120 s is far beyond the worst realistic grid render (≤ 64 keyframe
    // decodes + one AVIF encode); anything longer is a hung worker.
    const timer = setTimeout(() => finish(null), 120_000);

    worker.onmessage = (e) => {
      const msg = e.data;
      if (msg.type === "thumbgridResult" && msg.thumbgridBytes) {
        dbg(
          `[upload] Thumbgrid: client grid rendered — ${(msg.thumbgridBytes.length / 1024).toFixed(0)} KB AVIF`,
        );
        if (msg.posterBytes) state.posterAvif = new Blob([msg.posterBytes as BlobPart], { type: "image/avif" });
        finish(new Blob([msg.thumbgridBytes as BlobPart], { type: "image/avif" }));
      } else if (msg.type === "thumbgridError") {
        console.warn(
          "[upload] Direct-upload thumbgrid generation failed (non-fatal):",
          msg.message,
        );
        finish(null);
      }
    };
    worker.onerror = () => {
      console.warn("[upload] Direct-upload thumbgrid worker error (non-fatal)");
      finish(null);
    };

    // Transfer the buffer: the main thread has no further use for these
    // bytes after this point (the upload body streams from the File).
    worker.postMessage({ type: "thumbgrid", zmbcBytes: bytes }, { transfer: [bytes.buffer] });
  });
}

// ── Transcode Result (Download-only mode) ────────────────────────────

/**
 * Show the download result card after an AV1 encode.
 *
 * The `.mkv` the browser just produced is `state.file` — exactly what
 * `downloadZmbc()` streams — so the same card and button save the rendition
 * before (or instead of) uploading it. The `.zmbc + .meta.json` action is
 * hidden: `buildMetaPayload()` describes a `.zmbc`, and there are none.
 */
function showAv1DownloadResult(
  mkvBytes: Uint8Array,
  mkvFileName: string,
  durationMs: number,
): void {
  const transcodeResult = document.getElementById("upload-transcode-result");
  if (!transcodeResult) return;
  transcodeResult.hidden = false;

  const seconds = durationMs > 0 ? durationMs / 1000 : 0;
  const infoEl = document.getElementById("upload-transcode-info");
  if (infoEl) {
    const rows: { label: string; value: string }[] = [
      { label: "Format", value: "AV1 + Opus (.mkv)" },
      { label: "Size", value: formatSize(mkvBytes.length) },
      {
        label: "Resolution",
        value: state.av1Width > 0 ? `${state.av1Width} × ${state.av1Height}` : "?",
      },
      { label: "Duration", value: `${seconds.toFixed(1)} s` },
      { label: "Keyframes", value: String(state.gopCount) },
      { label: "Chroma", value: state.av1Chroma ?? "?" },
    ];
    infoEl.innerHTML = rows
      .map(
        (r) => `
      <div class="upload-transcode-info-cell">
        <span class="upload-transcode-info-label">${r.label}</span>
        <span class="upload-transcode-info-value">${r.value}</span>
      </div>
    `,
      )
      .join("");
  }

  const detailEl = document.getElementById("upload-transcode-detail");
  if (detailEl) {
    detailEl.textContent =
      `${mkvFileName} · ${formatSize(mkvBytes.length)} · ${seconds.toFixed(1)}s`;
  }

  // The primary button saves `state.file`; only its label is format-specific.
  const downloadText = document
    .getElementById("upload-download-btn")
    ?.querySelector<HTMLElement>(".upload-btn-text");
  if (downloadText) downloadText.textContent = "Download .mkv";
  const metaBtn = document.getElementById("upload-download-meta-btn");
  if (metaBtn) metaBtn.hidden = true;

  // The grid was captured from the encoded keyframes, so it is the rendition's
  // own contact sheet.
  const preview = document.getElementById("upload-thumbgrid-preview");
  const previewImg = document.getElementById("upload-thumbgrid-img") as HTMLImageElement | null;
  const previewCaption = document.getElementById("upload-thumbgrid-caption");
  if (preview && previewImg && state.thumbgridAvif) {
    state.thumbgridPreviewUrl = URL.createObjectURL(state.thumbgridAvif);
    previewImg.src = state.thumbgridPreviewUrl;
    if (previewCaption) {
      previewCaption.textContent =
        `${state.gopCount} keyframe thumbnail${state.gopCount === 1 ? "" : "s"}`;
    }
    preview.hidden = false;
  }
}

/** Show the transcode download result card after AVI encoding completes. */
function showTranscodeResult(
  zmbcBytes: Uint8Array,
  zmbcFileName: string,
  abortSignal?: AbortSignal,
): void {
  // Hide progress, show result card
  const progressSection = document.getElementById("upload-progress-section");
  const transcodeResult = document.getElementById("upload-transcode-result");
  if (!progressSection || !transcodeResult) return;

  progressSection.hidden = true;
  transcodeResult.hidden = false;

  // An AV1 rendition earlier in this session relabelled the shared download
  // button and hid the sidecar action; this card is a `.zmbc` again.
  const downloadText = document
    .getElementById("upload-download-btn")
    ?.querySelector<HTMLElement>(".upload-btn-text");
  if (downloadText) downloadText.textContent = "Download .zmbc";
  const metaBtn = document.getElementById("upload-download-meta-btn");
  if (metaBtn) metaBtn.hidden = false;

  // Re-read header from encoded bytes (already done in finishAviTranscode)
  // Populate the info grid
  const infoEl = document.getElementById("upload-transcode-info");
  if (infoEl) {
    const h = state.header;
    const rows: { label: string; value: string }[] = [];
    rows.push({ label: "Format", value: ".zmbc" });
    rows.push({ label: "Size", value: formatSize(zmbcBytes.length) });
    if (h) {
      rows.push({ label: "Resolution", value: `${h.width} × ${h.height}` });
      rows.push({ label: "Frames", value: state.frameCount.toLocaleString() });
      const fps = h.framerate_num / h.framerate_den;
      rows.push({ label: "Framerate", value: `${h.framerate_num}/${h.framerate_den} (${fps.toFixed(4)} Hz)` });
    } else {
      rows.push({ label: "Resolution", value: state.aviMeta ? `${state.aviMeta.width}×${state.aviMeta.height}` : "?" });
      rows.push({ label: "Frames", value: state.aviMeta?.frame_count.toLocaleString() || "?" });
    }
    rows.push({ label: "Compression", value: state.compressionMode === 1 ? "Zstd" : "Zlib" });

    infoEl.innerHTML = rows
      .map(
        (r) => `
      <div class="upload-transcode-info-cell">
        <span class="upload-transcode-info-label">${r.label}</span>
        <span class="upload-transcode-info-value">${r.value}</span>
      </div>
    `,
      )
      .join("");
  }

  // Update detail text
  const detailEl = document.getElementById("upload-transcode-detail");
  if (detailEl) {
    const kbSize = (zmbcBytes.length / 1024).toFixed(0);
    const seconds = state.aviMeta
      ? (state.aviMetas.length > 1 ? state.aviMetas : [state.aviMeta])
          .reduce((sum, m) => sum + m.frame_count / (m.fps_num / m.fps_den), 0)
          .toFixed(1)
      : "?";
    detailEl.textContent = `${zmbcFileName} · ${kbSize} KB · ${seconds}s`;
  }

  // Show the client-generated thumbgrid preview (rendered inside the
  // encode worker — the same real-AVIF contact sheet uploaded as
  // `<stem>-thumbgrid.avif`). The caption mirrors the fixed server
  // geometry from the header's gop_count (stride = ceil(gop/64)).
  const gridBlob = state.thumbgridAvif;
  const preview = document.getElementById("upload-thumbgrid-preview");
  const previewImg = document.getElementById("upload-thumbgrid-img") as HTMLImageElement | null;
  const previewCaption = document.getElementById("upload-thumbgrid-caption");
  if (preview && previewImg && gridBlob) {
    const gopCount = state.header?.gop_count ?? 0;
    const stride = gopCount > 64 ? Math.ceil(gopCount / 64) : 1;
    const thumbCount = gopCount > 0 ? Math.ceil(gopCount / stride) : 0;
    state.thumbgridPreviewUrl = URL.createObjectURL(gridBlob);
    previewImg.src = state.thumbgridPreviewUrl;
    if (previewCaption) {
      const strideNote = stride > 1 ? ` · every ${stride}th GOP` : "";
      previewCaption.textContent =
        `${thumbCount} GOP thumbnail${thumbCount === 1 ? "" : "s"}${strideNote}`;
    }
    preview.hidden = false;
  }

  // Hide the upload actions (upload-to-lowres / save-as are for .zmbc direct upload)
  const actions = document.getElementById("upload-actions");
  if (actions) actions.hidden = true;
  const fileInfo = document.getElementById("upload-file-info");
  if (fileInfo) fileInfo.hidden = true;

  // Show advanced GOP info panel for the transcoded .zmbc
  showGopPanel(zmbcBytes);

  // Show metadata editor + update UI for upload/save buttons
  // Also update the file info grid to show .zmbc info instead of AVI info
  updateFileInfo();
  showMetaSection();
  prefillMetaTitle(zmbcFileName);
  updateUI();
  state.pouet.bindEvents();
  // Tracked so __uploadCleanup can cancel it (see the first auto-search site).
  _uploadAutoSearchTimer = setTimeout(() => autoSearchPouet(), 800);
  showGopPanel(zmbcBytes);

  const statusEl = document.getElementById("upload-status");
  if (statusEl) {
    statusEl.textContent = `Download ${zmbcFileName} or add metadata first, then download with metadata.`;
    statusEl.className = "upload-status ready";
  }

  dbg(`[upload] Download result shown: ${zmbcFileName} (${(zmbcBytes.length / 1024).toFixed(0)} KB)`);
}

/** Download just the .zmbc file. */
function downloadZmbc(): void {
  const blob = uploadBody();
  if (!blob) return;
  const fileName = state.file?.name || "transcoded.zmbc";
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = fileName;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  URL.revokeObjectURL(url);
  dbg(`[upload] Downloaded: ${fileName}`);
  showNotification(`💾 Downloaded ${fileName}`);
}

/** Download .zmbc + .meta.json (trigger two downloads).
 * Browsers queue or show multiple downloads from the same user gesture,
 * so most users get both files. If the second is blocked, clicking the
 * button again triggers just the .meta.json (the .zmbc is already saved).
 */
function downloadZmbcWithMeta(): void {
  if (!state.file) return;

  const baseName = (state.file?.name || "transcoded").replace(/\.zmbc$/i, "");
  const metaFileName = `${baseName}.meta.json`;

  // 1. Download .zmbc immediately
  downloadZmbc();

  // 2. Build and trigger .meta.json download
  const payload = buildMetaPayload();
  const json = JSON.stringify(payload, null, 2);
  const metaBlob = new Blob([json], { type: "application/json" });
  const metaUrl = URL.createObjectURL(metaBlob);

  const a = document.createElement("a");
  a.href = metaUrl;
  a.download = metaFileName;
  a.style.display = "none";
  document.body.appendChild(a);
  a.click();

  // Clean up
  setTimeout(() => {
    document.body.removeChild(a);
    URL.revokeObjectURL(metaUrl);
    dbg(`[upload] Downloads triggered: .zmbc + ${metaFileName}`);
    showNotification(`📦 Downloads started: ${state.file?.name || "video.zmbc"} + ${metaFileName}`);
  }, 500);
}

/** Reveal the metadata editor below the download result. */
// ── Save As (Download) ────────────────────────────────────────────────

function saveAs(): void {
  const blob = uploadBody();
  if (!blob) return;

  const fileName = state.file?.name || "untitled.zmbc";
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = fileName;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  URL.revokeObjectURL(url);

  const statusEl = document.getElementById("upload-status");
  if (statusEl) {
    statusEl.textContent = `Saved ${fileName}`;
    statusEl.className = "upload-status ready";
  }
}

// ── Helpers ────────────────────────────────────────────────────────────

/**
 * Sanitize a filename for safe use in S3 object keys and URLs.
 * Strips any directory components (path traversal protection)
 * and removes `..`, `.`, and empty segments.
 */
function sanitizeFilename(name: string): string {
  // Normalise separators: Windows backslash → forward slash
  const normalized = name.replace(/\\/g, "/");
  // Split, collapse, strip dot-segments
  const parts = normalized.split("/").filter((p) => p !== "." && p !== ".." && p !== "");

  // Only the final component is the filename
  const safe = parts.length > 0 ? parts[parts.length - 1] : "uploaded_file.zmbc";

  // Reject hidden files or empty names
  if (!safe || safe.startsWith(".")) return "uploaded_file.zmbc";
  // The Worker accepts letters, digits, `.`, `_`, `-` only (starting with a
  // letter or digit, ≤ 160 chars): map everything else to `_` so
  // "Second Reality.zmbc" uploads as "Second_Reality.zmbc" instead of being
  // refused — and so the `.zmbc`, `-thumbgrid.avif` and `.meta.json` keys,
  // all derived from this, agree.
  let clean = safe.replace(/[^A-Za-z0-9._-]+/g, "_").replace(/^[^A-Za-z0-9]+/, "");
  const ext = clean.match(/\.[A-Za-z0-9]+$/)?.[0] ?? "";
  if (clean.length > 140) clean = clean.slice(0, 140 - ext.length) + ext;
  if (!clean || clean === ext) return "uploaded_file.zmbc";
  return clean;
}


/**
 * Map a file name to the Content-Type and Cache-Control headers that should
 * be set on the uploaded S3 object.
 *
 *   .zmbc        → application/octet-stream, immutable (cached forever)
 *   .thumb.avif  → image/avif,                  immutable (cached forever)
 *   .meta.json   → application/json,            short TTL + stale-while-revalidate
 */
function getUploadHeaders(fileName: string): {
  contentType: string;
  cacheControl: string;
} {
  if (fileName.endsWith(".meta.json")) {
    return {
      contentType: "application/json",
      cacheControl: "public, max-age=86400, stale-while-revalidate=3600",
    };
  }
  if (fileName.endsWith(".thumb.avif")) {
    return {
      contentType: "image/avif",
      cacheControl: "public, max-age=31536000, immutable",
    };
  }
  if (fileName.endsWith(".thumb.png")) {
    return {
      contentType: "image/png",
      cacheControl: "public, max-age=31536000, immutable",
    };
  }
  // Default: .zmbc and everything else
  return {
    contentType: "application/octet-stream",
    cacheControl: "public, max-age=31536000, immutable",
  };
}

// ── Exposed for the upload-quota test suite ─────────────────────────────
export { checkUploadQuotaBeforeStarting };
