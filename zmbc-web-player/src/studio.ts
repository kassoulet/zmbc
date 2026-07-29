/**
 * Studio view — video metadata editing for .zmbc captures.
 *
 * Route: `#/studio?url=...`
 *
 * Features:
 *   - Load a .zmbc file + existing .meta.json sidecar
 *   - Edit title, description, group, platform, type, release details, popularity
 *   - Pouët API search widget (find and apply production metadata)
 *   - Thumbnail selector using the WASM decoder (16 evenly-spaced frames)
 *   - Download updated .meta.json sidecar
 *   - (Future: POST to media server to persist the sidecar)
 *
 * The .meta.json follows the ManifestEntry schema from manifest.ts.
 */

import { TIMEOUT_META_SIDECAR, TIMEOUT_FILE_PROBE, TIMEOUT_POUET_API } from "zmbc-web-player-shared/timeouts";
import { formatSize } from "zmbc-web-player-shared/dom-helpers";
import { Decoder, HeaderInfo } from "zmbc-web-player-shared/decoder";
import { escapeHtml } from "zmbc-web-player-shared/dom";
import { canvasToDataURL } from "zmbc-web-player-shared/image-format";
import { pixelFormatLabel, audioLabel, compressionLabel } from "zmbc-web-player-shared/format-helpers";
import { navigate } from "./router";

// ── Constants ──────────────────────────────────────────────────────────

/** Number of evenly-spaced thumbnail candidates to pre-generate. */
const THUMBNAIL_CANDIDATES = 16;
/** Pouët API endpoints. */
const POUET_SEARCH_URL = "https://api.pouet.net/v1/search/prod/";
const POUET_PROD_URL = "https://api.pouet.net/v1/prod/";

// ── Types ──────────────────────────────────────────────────────────────

/** Shape of a .meta.json sidecar file (subset of ManifestEntry + extras). */
interface VideoMeta {
  title: string;
  description?: string;
  tags?: string[];
  group?: string;
  platform?: string;
  type?: string;
  releaseDate?: string;
  releaseParty?: string;
  compo?: string;
  ranked?: number;
  popularity?: number;
  thumbnail?: string;
  /** Keyframe index used for thumbnail (optional, for regeneration). */
  thumbnail_keyframe?: number;
  /** Visibility: "public" (default), "private", or "unlisted". */
  visibility?: "public" | "private" | "unlisted";
  /** Pouët ID for provenance. */
  pouet_id?: number;
  /** Any extra fields from manifest (width, height, etc.) are read-only. */
  [key: string]: unknown;
}

/** A scored candidate from Pouët search. */
interface PouetCandidate {
  meta: {
    title: string;
    pouet_id: number;
    type: string;
    release_date: string;
    groups: string[];
    author: string | null;
    platforms: string[];
    release_party: string | null;
    compo: string | null;
    ranked: number | null;
    vote_avg: number;
    popularity: number;
  };
  score: number;
}

/** Thumbnail candidate info. */
interface ThumbnailCandidate {
  frame: number;
  dataUrl: string;
  selected: boolean;
}

// ── State ──────────────────────────────────────────────────────────────

interface StudioState {
  url: string;
  header: HeaderInfo | null;
  decoder: Decoder | null;
  originalMeta: VideoMeta | null;   // as loaded from .meta.json
  meta: VideoMeta | null;           // current edited values
  thumbnailCandidates: ThumbnailCandidate[];
  selectedThumbnailFrame: number | null;
  /** Current frame displayed in the live preview canvas. */
  previewFrame: number;
  pouetCandidates: PouetCandidate[];
  pouetSearching: boolean;
  pouetLastQuery: string;
  pouetError: string | null;
  saving: boolean;
  saved: boolean;
}

let state: StudioState = {
  url: "",
  header: null,
  decoder: null,
  originalMeta: null,
  meta: null,
  thumbnailCandidates: [],
  selectedThumbnailFrame: null,
  previewFrame: 0,
  pouetCandidates: [],
  pouetSearching: false,
  pouetLastQuery: "",
  pouetError: null,
  saving: false,
  saved: false,
};

// ── Render entry point ─────────────────────────────────────────────────

export async function renderStudio(container: HTMLElement, url: string): Promise<void> {
  state.url = url;
  state.saved = false;

  // Register cleanup so main.ts can free WASM memory on route change
  (container as any).__studioCleanup = cleanupDecoder;

  container.innerHTML = TEMPLATE;

  // Back button
  document.getElementById("studio-back")!.addEventListener("click", () => {
    navigate("/");
  });

  const statusEl = document.getElementById("studio-status")!;
  statusEl.textContent = "Loading video…";

  try {
    // 1. Load the .zmbc decoder and get header info
    const decoder = new Decoder();
    state.decoder = decoder;
    await decoder.initWasm();
    state.header = await decoder.loadStreaming(url);

    // 2. Load existing .meta.json if it exists
    await loadMetaSidecar();

    // 3. Populate the form
    populateForm();

    // 4. Show video info card
    renderVideoInfo();

    // 5. Generate thumbnail candidates (async, shows spinner)
    generateThumbnailCandidates();

    statusEl.textContent = "Ready";
    statusEl.className = "studio-status ready";
  } catch (e: any) {
    statusEl.textContent = `Error: ${e.message}`;
    statusEl.className = "studio-status error";
    return;
  }

  // Bind events
  bindEvents();
}

// ── Template ───────────────────────────────────────────────────────────

const TEMPLATE = `
<div class="studio">
  <header class="studio-header">
    <button id="studio-back" class="back-btn">← Back</button>
    <span class="logo-3d">ZMBC</span>
    <span class="logo-sub">zmbc.stream</span>
    <span class="studio-title">Studio</span>
    <span id="studio-status" class="studio-status">Loading…</span>
    <nav class="studio-nav">
      <a href="#/upload" class="nav-link nav-link-accent">⬆ Upload</a>
      <a href="#/about" class="nav-link">ℹ️ About</a>
    </nav>
  </header>

  <div class="studio-content">
    <div class="studio-layout">

      <!-- ── Left Column: Basic Info & Pouët ── -->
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
                <label for="meta-description" class="studio-label">Description / Type</label>
                <input type="text" id="meta-description" class="studio-input" placeholder="e.g. demo, 64k, intro" />
              </div>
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
                <input type="text" id="meta-group" class="studio-input" placeholder="Production group" />
              </div>
              <div class="studio-field">
                <label for="meta-platform" class="studio-label">Platform</label>
                <input type="text" id="meta-platform" class="studio-input" placeholder="e.g. MS-DOS, Amiga, C64" />
              </div>
              <div class="studio-field">
                <label class="studio-label">Visibility</label>
                <div class="visibility-selector" id="visibility-selector">
                  <label class="visibility-option" data-value="public">
                    <input type="radio" name="meta-visibility" value="public" checked />
                    <span class="vis-icon">🌐</span>
                    <div class="vis-info">
                      <span class="vis-label">Public</span>
                      <span class="vis-desc">Shown to everyone on the browse page</span>
                    </div>
                  </label>
                  <label class="visibility-option" data-value="unlisted">
                    <input type="radio" name="meta-visibility" value="unlisted" />
                    <span class="vis-icon">🔗</span>
                    <div class="vis-info">
                      <span class="vis-label">Unlisted</span>
                      <span class="vis-desc">Hidden from browse, accessible via direct link</span>
                    </div>
                  </label>
                  <label class="visibility-option" data-value="private">
                    <input type="radio" name="meta-visibility" value="private" />
                    <span class="vis-icon">🔒</span>
                    <div class="vis-info">
                      <span class="vis-label">Private</span>
                      <span class="vis-desc">Hidden everywhere (requires direct URL access)</span>
                    </div>
                  </label>
                </div>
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

      <!-- ── Right Column: Video Info & Thumbnail ── -->
      <div class="studio-col studio-col-side">

        <!-- Video Info (read-only) -->
        <section class="studio-card">
          <div class="studio-card-header">
            <span>🎬</span>
            <span class="fw-semibold">Video Info</span>
            <span class="studio-badge-readonly">read-only</span>
          </div>
          <div class="studio-card-body" id="video-info-body">
            <div class="studio-info-row">
              <span class="studio-info-label">Resolution</span>
              <span class="studio-info-value" id="info-resolution">—</span>
            </div>
            <div class="studio-info-row">
              <span class="studio-info-label">Frames</span>
              <span class="studio-info-value" id="info-frames">—</span>
            </div>
            <div class="studio-info-row">
              <span class="studio-info-label">Framerate</span>
              <span class="studio-info-value" id="info-framerate">—</span>
            </div>
            <div class="studio-info-row">
              <span class="studio-info-label">Pixel Format</span>
              <span class="studio-info-value" id="info-pixel-format">—</span>
            </div>
            <div class="studio-info-row">
              <span class="studio-info-label">Compression</span>
              <span class="studio-info-value" id="info-compression">—</span>
            </div>
            <div class="studio-info-row">
              <span class="studio-info-label">Audio</span>
              <span class="studio-info-value" id="info-audio">—</span>
            </div>
            <div class="studio-info-row">
              <span class="studio-info-label">File size</span>
              <span class="studio-info-value" id="info-file-size">—</span>
            </div>
          </div>
        </section>

        <!-- Thumbnail Selector -->
        <section class="studio-card">
          <div class="studio-card-header">
            <span>🖼️</span>
            <span class="fw-semibold">Thumbnail</span>
            <span class="studio-badge-readonly">pick any frame</span>
          </div>
          <div class="studio-card-body">
            <!-- Live preview canvas -->
            <div class="studio-thumb-preview">
              <canvas id="studio-thumb-canvas" class="studio-thumb-canvas"></canvas>
            </div>

            <!-- Frame scrubber + nav -->
            <div class="studio-thumb-nav">
              <button id="studio-thumb-prev" class="studio-btn studio-btn-small" title="Previous frame">◀</button>
              <span id="studio-thumb-frame-label" class="studio-thumb-frame-label">Frame 0 / 0</span>
              <button id="studio-thumb-next" class="studio-btn studio-btn-small" title="Next frame">▶</button>
            </div>
            <input type="range" id="studio-thumb-scrubber" class="studio-thumb-scrubber"
                   min="0" max="0" value="0" />

            <!-- Select button -->
            <button id="studio-thumb-select-btn" class="studio-btn studio-btn-primary studio-btn-full">
              📷 Select Current Frame as Thumbnail
            </button>

            <!-- Current selected thumbnail preview -->
            <div id="thumbnail-current" class="thumbnail-current" style="display:none">
              <div class="thumbnail-placeholder">No thumbnail selected</div>
            </div>

            <!-- Quick-select candidate grid (pre-generated evenly-spaced frames) -->
            <div id="thumbnail-grid" class="thumbnail-grid">
              <div class="thumbnail-loading">Generating candidates…</div>
            </div>
          </div>
        </section>
      </div>
    </div>

    <!-- ── Action Bar ── -->
    <div class="studio-actions">
      <button id="studio-save-btn" class="studio-btn studio-btn-primary studio-btn-lg">
        💾 Save .meta.json
      </button>
      <span id="studio-save-status" class="studio-save-status"></span>
      <button id="studio-reset-btn" class="studio-btn studio-btn-outline">Reset</button>
    </div>
  </div>
</div>
`;

// ── Meta sidecar loading ────────────────────────────────────────────────

async function loadMetaSidecar(): Promise<void> {
  // Derive .meta.json URL from the .zmbc URL
  const metaUrl = state.url.replace(/\.zmbc(?:\?.*)?$/, ".meta.json");
  try {
    const resp = await fetch(metaUrl, { signal: AbortSignal.timeout(TIMEOUT_META_SIDECAR) });
    if (resp.ok) {
      state.originalMeta = (await resp.json()) as VideoMeta;
      // Deep-clone for editing
      state.meta = JSON.parse(JSON.stringify(state.originalMeta));
    } else {
      // No sidecar exists — start with empty metadata
      state.meta = { title: extractTitle(state.url) };
    }
  } catch {
    // Network error or no sidecar — start fresh
    state.meta = { title: extractTitle(state.url) };
  }
}

function extractTitle(url: string): string {
  const raw = url.split("/").pop() || url;
  try {
    return decodeURIComponent(raw).replace(/\.zmbc$/i, "");
  } catch {
    return raw.replace(/\.zmbc$/i, "");
  }
}

// ── Form population ────────────────────────────────────────────────────

function populateForm(): void {
  const m = state.meta;
  if (!m) return;

  setVal("meta-title", m.title || "");
  setVal("meta-description", m.description || "");
  setVal("meta-type", m.type || "");
  setVal("meta-group", m.group || "");
  setVal("meta-platform", m.platform || "");
  setVisibility(m.visibility || "public");
  setVal("meta-release-date", m.releaseDate || "");
  setVal("meta-release-party", m.releaseParty || "");
  setVal("meta-compo", m.compo || "");
  if (m.ranked != null) setVal("meta-ranked", String(m.ranked));
  if (m.popularity != null) setVal("meta-popularity", String(m.popularity));
}

/** Read form values back into state.meta. */
function readForm(): VideoMeta {
  if (!state.meta) state.meta = { title: "" };
  const m = state.meta;
  m.title = getVal("meta-title") || m.title;
  m.description = getVal("meta-description") || undefined;
  m.type = getVal("meta-type") || undefined;
  m.group = getVal("meta-group") || undefined;
  m.platform = getVal("meta-platform") || undefined;
  m.visibility = getVisibility();
  m.releaseDate = getVal("meta-release-date") || undefined;
  m.releaseParty = getVal("meta-release-party") || undefined;
  m.compo = getVal("meta-compo") || undefined;
  const ranked = getVal("meta-ranked");
  m.ranked = ranked ? parseInt(ranked, 10) : undefined;
  const popularity = getVal("meta-popularity");
  m.popularity = popularity ? parseFloat(popularity) : undefined;
  return m;
}

// ── Video info ─────────────────────────────────────────────────────────

function renderVideoInfo(): void {
  const h = state.header;
  if (!h) return;

  setText("info-resolution", `${h.width} × ${h.height}`);
  setText("info-frames", String(state.decoder?.frameCount ?? "?"));

  const fps = h.framerate_num / h.framerate_den;
  setText("info-framerate", `${h.framerate_num}/${h.framerate_den} (${fps.toFixed(4)} Hz)`);

  setText("info-pixel-format", pixelFormatLabel(h.pixel_format));
  setText("info-compression", compressionLabel(h.compression));
  setText("info-audio", audioLabel(h.audio_codec));

  // File size via fetch Content-Length (best-effort)
  fetch(state.url, { method: "HEAD", signal: AbortSignal.timeout(TIMEOUT_FILE_PROBE) })
    .then((resp) => {
      const len = resp.headers.get("Content-Length");
      if (len) setText("info-file-size", formatSize(parseInt(len, 10)));
    })
    .catch(() => {});
}

// ── Live preview ──────────────────────────────────────────────────────

/** Show a decoded frame on the live preview canvas. */
async function showPreviewFrame(frameIndex: number): Promise<void> {
  const decoder = state.decoder;
  const canvas = document.getElementById("studio-thumb-canvas") as HTMLCanvasElement | null;
  if (!decoder || !canvas) return;

  const fc = decoder.frameCount;
  if (fc === 0) return;

  const idx = Math.max(0, Math.min(fc - 1, frameIndex));
  state.previewFrame = idx;

  try {
    const result = await decoder.decodeFrameAt(idx);
    const ctx = canvas.getContext("2d")!;
    canvas.width = result.width;
    canvas.height = result.height;
    const imgData = new ImageData(
      new Uint8ClampedArray(result.pixels),
      result.width,
      result.height,
    );
    ctx.putImageData(imgData, 0, 0);

    // Update label
    const label = document.getElementById("studio-thumb-frame-label");
    if (label) label.textContent = `Frame ${idx + 1} / ${fc}`;

    // Update scrubber
    const scrubber = document.getElementById("studio-thumb-scrubber") as HTMLInputElement | null;
    if (scrubber) scrubber.value = String(idx);
  } catch {
    // Ignore decode errors
  }
}

// ── Thumbnail generation ───────────────────────────────────────────────

async function generateThumbnailCandidates(): Promise<void> {
  const decoder = state.decoder;
  const header = state.header;
  if (!decoder || !header) return;

  const gridEl = document.getElementById("thumbnail-grid");
  const canvEl = document.getElementById("studio-thumb-canvas") as HTMLCanvasElement | null;
  if (!gridEl) return;

  const frameCount = decoder.frameCount;
  if (frameCount === 0) {
    gridEl.innerHTML = `<div class="thumbnail-loading">No frames available.</div>`;
    return;
  }

  // ── Set up the live preview ─────────────────────────────────────────
  const existingKeyframe = state.meta?.thumbnail_keyframe ?? null;
  const initialFrame = existingKeyframe ?? 0;
  state.previewFrame = initialFrame;

  // Configure the scrubber
  const scrubber = document.getElementById("studio-thumb-scrubber") as HTMLInputElement;
  if (scrubber) {
    scrubber.max = String(frameCount - 1);
    scrubber.value = String(initialFrame);
  }

  // Show the initial frame on the live preview canvas
  if (canvEl) {
    // Set a fixed display size so the canvas fills the card nicely.
    const maxPreviewW = 300;
    const maxPreviewH = 200;
    const scale = Math.min(maxPreviewW / header.width, maxPreviewH / header.height, 1);
    canvEl.style.width = `${Math.round(header.width * scale)}px`;
    canvEl.style.height = `${Math.round(header.height * scale)}px`;
  }
  showPreviewFrame(initialFrame);

  // ── Pre-generate evenly-spaced candidates for the quick-select grid ─
  gridEl.innerHTML = `<div class="thumbnail-loading">Generating ${THUMBNAIL_CANDIDATES} candidates…</div>`;

  const candidates: ThumbnailCandidate[] = [];

  const step = Math.max(1, Math.floor(frameCount / THUMBNAIL_CANDIDATES));
  const indices: number[] = [];
  for (let i = 0; i < THUMBNAIL_CANDIDATES && indices.length < THUMBNAIL_CANDIDATES; i++) {
    const frame = Math.min(i * step, frameCount - 1);
    indices.push(frame);
  }
  // Always include the existing keyframe if not already in the list
  if (existingKeyframe !== null && !indices.includes(existingKeyframe)) {
    indices[indices.length - 1] = existingKeyframe;
  }

  const uniqueIndices = [...new Set(indices)].sort((a, b) => a - b);

  for (const frameIdx of uniqueIndices) {
    try {
      const result = await decoder.decodeFrameAt(frameIdx);
      const safe = new Uint8Array(result.pixels);
      const tmpC = document.createElement("canvas");
      tmpC.width = result.width;
      tmpC.height = result.height;
      const ctx = tmpC.getContext("2d")!;
      const imgData = new ImageData(
        new Uint8ClampedArray(safe.buffer, safe.byteOffset, safe.byteLength),
        result.width,
        result.height,
      );
      ctx.putImageData(imgData, 0, 0);
      const dataUrl = canvasToDataURL(tmpC);

      candidates.push({
        frame: frameIdx,
        dataUrl,
        selected: existingKeyframe === frameIdx,
      });
    } catch {
      // Skip frames that fail to decode
    }
  }

  state.thumbnailCandidates = candidates;

  // Set selected from existing meta or fall back to first candidate
  if (existingKeyframe !== null) {
    state.selectedThumbnailFrame = existingKeyframe;
  } else if (candidates.length > 0) {
    state.selectedThumbnailFrame = candidates[0].frame;
    candidates[0].selected = true;
  }

  renderThumbnailGrid();
}

function renderThumbnailGrid(): void {
  const gridEl = document.getElementById("thumbnail-grid");
  const currentEl = document.getElementById("thumbnail-current");
  if (!gridEl || !currentEl) return;

  if (state.thumbnailCandidates.length === 0) {
    gridEl.innerHTML = `<div class="thumbnail-loading">No candidates generated.</div>`;
    return;
  }

  // Update the selected-thumbnail preview badge.
  updateSelectedThumbnailDisplay();

  // Render grid
  gridEl.innerHTML = state.thumbnailCandidates
    .map(
      (tc) => `
    <div class="thumbnail-option ${tc.selected ? "selected" : ""}"
         data-frame="${tc.frame}">
      <img src="${tc.dataUrl}" alt="Frame ${tc.frame}" loading="lazy"
           class="thumbnail-img" style="image-rendering: pixelated;" />
      <div class="thumbnail-frame-label">#${tc.frame}</div>
    </div>
  `
    )
    .join("");

  // Bind click — clicking a candidate selects it AND jumps the live preview to that frame
  gridEl.querySelectorAll(".thumbnail-option").forEach((el) => {
    el.addEventListener("click", () => {
      const frame = parseInt((el as HTMLElement).dataset.frame || "0", 10);
      selectThumbnailFrame(frame);
      // Also show the frame in the live preview for confirmation.
      showPreviewFrame(frame);
    });
  });
}

/** Mark a frame as the selected thumbnail and update all displays. */
function selectThumbnailFrame(frame: number): void {
  state.selectedThumbnailFrame = frame;

  // Update candidate grid selection.
  const gridEl = document.getElementById("thumbnail-grid");
  if (gridEl) {
    gridEl.querySelectorAll(".thumbnail-option").forEach((e) => {
      const f = parseInt((e as HTMLElement).dataset.frame || "-1", 10);
      e.classList.toggle("selected", f === frame);
    });
  }

  // Update candidates array.
  for (const tc of state.thumbnailCandidates) {
    tc.selected = tc.frame === frame;
  }

  updateSelectedThumbnailDisplay();
}

/** Refresh the "selected thumbnail" preview badge. */
function updateSelectedThumbnailDisplay(): void {
  const currentEl = document.getElementById("thumbnail-current");
  if (!currentEl) return;

  const selectedFrame = state.selectedThumbnailFrame;

  if (selectedFrame !== null) {
    // Try to find a pre-generated candidate; if not found, show placeholder.
    const tc = state.thumbnailCandidates.find((c) => c.frame === selectedFrame);
    if (tc) {
      currentEl.style.display = "block";
      currentEl.innerHTML = `
        <div class="thumbnail-current-header">
          <span class="thumbnail-current-badge">Selected: Frame #${tc.frame}</span>
        </div>
        <img src="${tc.dataUrl}" alt="Selected thumbnail" class="thumbnail-current-img"
             style="image-rendering: pixelated;" />
      `;
    } else {
      currentEl.style.display = "block";
      currentEl.innerHTML = `
        <div class="thumbnail-current-header">
          <span class="thumbnail-current-badge">Selected: Frame #${selectedFrame}</span>
        </div>
        <div class="thumbnail-current-placeholder">✓ Frame ${selectedFrame} picked</div>
      `;
    }
  } else {
    currentEl.style.display = "none";
    currentEl.innerHTML = `<div class="thumbnail-placeholder">No thumbnail selected</div>`;
  }
}

// ── Pouët search ──────────────────────────────────────────────────────

async function searchPouet(query: string): Promise<void> {
  if (!query.trim()) return;

  state.pouetSearching = true;
  state.pouetLastQuery = query;
  state.pouetError = null;
  updatePouetStatus("Searching…", "searching");

  try {
    const resp = await fetch(`${POUET_SEARCH_URL}?q=${encodeURIComponent(query)}`, {
      signal: AbortSignal.timeout(TIMEOUT_POUET_API),
    });
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);

    const data = await resp.json();
    if (!data.success || !data.results) {
      state.pouetCandidates = [];
      updatePouetStatus("No results found.", "empty");
      renderPouetResults();
      return;
    }

    // Score and sort candidates
    const scored: { meta: any; score: number }[] = [];
    for (const [prodId, prod] of Object.entries(data.results) as [string, any][]) {
      const prodName: string = prod.name || "";
      const score = nameSimilarity(query, prodName);
      if (score >= 0.3) {
        scored.push({
          meta: simplifyProduction(prod, parseInt(prodId, 10)),
          score,
        });
      }
    }

    scored.sort((a, b) => b.score - a.score);

    state.pouetCandidates = scored;
    updatePouetStatus(
      scored.length > 0
        ? `Found ${scored.length} candidate${scored.length !== 1 ? "s" : ""}`
        : "No close matches found.",
      scored.length > 0 ? "found" : "empty"
    );
    renderPouetResults();
  } catch (e: any) {
    if (e.name === "TimeoutError") {
      state.pouetError = "Search timed out. The Pouët API may not support browser CORS — try entering a Pouët ID directly.";
    } else if (e.message?.includes("Failed to fetch") || e.message?.includes("NetworkError")) {
      state.pouetError = "Cannot reach Pouët API from the browser (CORS). Enter a Pouët ID manually, or we'll add a server proxy later.";
    } else {
      state.pouetError = `Search failed: ${e.message}`;
    }
    updatePouetStatus(state.pouetError, "error");
    state.pouetCandidates = [];
    renderPouetResults();
  } finally {
    state.pouetSearching = false;
  }
}

async function fetchPouetById(id: number): Promise<void> {
  if (!id || id <= 0) return;

  state.pouetSearching = true;
  state.pouetError = null;
  updatePouetStatus(`Fetching Pouët #${id}…`, "searching");

  try {
    const resp = await fetch(`${POUET_PROD_URL}${id}/`, {
      signal: AbortSignal.timeout(TIMEOUT_POUET_API),
    });
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);

    const data = await resp.json();
    if (!data.production) {
      updatePouetStatus(`Production #${id} not found.`, "empty");
      return;
    }

    const simplified = simplifyProduction(data.production, id);
    state.pouetCandidates = [{ meta: simplified, score: 1.0 }];
    updatePouetStatus(`Found: ${simplified.title}`, "found");
    renderPouetResults();
  } catch (e: any) {
    if (e.name === "TimeoutError" || e.message?.includes("Failed to fetch")) {
      state.pouetError = "Cannot reach Pouët API from the browser (CORS). Enter a Pouët ID manually, or we'll add a server proxy later.";
    } else {
      state.pouetError = `Fetch failed: ${e.message}`;
    }
    updatePouetStatus(state.pouetError, "error");
  } finally {
    state.pouetSearching = false;
  }
}

function applyPouetCandidate(candidate: PouetCandidate): void {
  const m = candidate.meta;
  readForm();  // Save any manual edits first

  const meta = state.meta || { title: "" };
  meta.title = m.title || meta.title;
  meta.description = m.type || meta.description;
  meta.type = m.type || meta.type;
  meta.group = m.author || (m.groups?.[0]) || meta.group;
  meta.platform = m.platforms?.[0] || meta.platform;
  meta.releaseDate = m.release_date || meta.releaseDate;
  meta.releaseParty = m.release_party || meta.releaseParty;
  meta.compo = m.compo || meta.compo;
  meta.ranked = m.ranked ?? meta.ranked;
  meta.popularity = m.popularity ?? meta.popularity;
  meta.pouet_id = m.pouet_id;

  state.meta = meta;
  populateForm();
}

function renderPouetResults(): void {
  const el = document.getElementById("pouet-results");
  if (!el) return;

  if (state.pouetCandidates.length === 0) {
    el.innerHTML = "";
    return;
  }

  el.innerHTML = state.pouetCandidates
    .map(
      (pc, idx) => `
    <div class="pouet-candidate" data-index="${idx}">
      <div class="pouet-candidate-header">
        <strong>${escapeHtml(pc.meta.title)}</strong>
        ${pc.meta.pouet_id ? `<span class="badge">#${pc.meta.pouet_id}</span>` : ""}
        <span class="pouet-score">${(pc.score * 100).toFixed(0)}% match</span>
      </div>
      <div class="pouet-candidate-details">
        by ${escapeHtml(pc.meta.author || "?")}
        ${pc.meta.release_date ? `(${pc.meta.release_date.slice(0, 10)})` : ""}
        · <span class="type-badge type-${pc.meta.type || "unknown"}">${escapeHtml(pc.meta.type || "?")}</span>
        ${pc.meta.vote_avg ? `· ★ ${pc.meta.vote_avg.toFixed(1)} / 10` : ""}
      </div>
      ${pc.meta.groups?.length ? `<div class="pouet-candidate-meta">Group: ${escapeHtml(pc.meta.groups.join(", "))}</div>` : ""}
      ${pc.meta.platforms?.length ? `<div class="pouet-candidate-meta">Platform: ${escapeHtml(pc.meta.platforms.join(", "))}</div>` : ""}
      <button class="studio-btn studio-btn-small studio-btn-primary apply-pouet-btn" data-index="${idx}">
        Apply
      </button>
    </div>
  `
    )
    .join("");

  // Bind Apply buttons
  el.querySelectorAll(".apply-pouet-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      const idx = parseInt((btn as HTMLElement).dataset.index || "0", 10);
      const candidate = state.pouetCandidates[idx];
      if (candidate) {
        applyPouetCandidate(candidate);
        // Scroll to form
        document.getElementById("meta-title")?.scrollIntoView({ behavior: "smooth" });
        document.getElementById("meta-title")?.focus();
      }
    });
  });
}

function updatePouetStatus(msg: string, type: string): void {
  const el = document.getElementById("pouet-status");
  if (!el) return;
  el.textContent = msg;
  el.className = `pouet-status pouet-status-${type}`;
  el.style.display = "block";
}

// ── Pouët helpers (ported from farm) ────────────────────────────────────

function nameSimilarity(a: string, b: string): number {
  const aL = a.toLowerCase().trim();
  const bL = b.toLowerCase().trim();
  if (aL === bL) return 1.0;
  if (aL.includes(bL) || bL.includes(aL)) {
    const longer = Math.max(aL.length, bL.length);
    const shorter = Math.min(aL.length, bL.length);
    return longer > 0 ? 0.8 * (shorter / longer) : 0.8;
  }
  const distance = levenshtein(aL, bL);
  const maxLen = Math.max(aL.length, bL.length);
  return maxLen === 0 ? 1.0 : 1.0 - distance / maxLen;
}

function levenshtein(s1: string, s2: string): number {
  if (s1.length < s2.length) return levenshtein(s2, s1);
  if (s2.length === 0) return s1.length;
  let prev = Array.from({ length: s2.length + 1 }, (_, i) => i);
  for (let i = 0; i < s1.length; i++) {
    const curr = [i + 1];
    for (let j = 0; j < s2.length; j++) {
      const cost = s1[i] === s2[j] ? 0 : 1;
      curr.push(Math.min(prev[j + 1] + 1, curr[j] + 1, prev[j] + cost));
    }
    prev = curr;
  }
  return prev[prev.length - 1];
}

function simplifyProduction(prod: any, id: number): any {
  const groups: string[] = [];
  if (prod.groups) {
    for (const g of prod.groups) {
      if (typeof g === "string") groups.push(g);
      else if (g?.name) groups.push(g.name);
    }
  }

  const platforms: string[] = [];
  if (prod.platforms) {
    if (Array.isArray(prod.platforms)) {
      for (const p of prod.platforms) {
        if (typeof p === "string") platforms.push(p);
        else if (p?.name) platforms.push(p.name);
      }
    } else {
      // Object with numeric keys
      for (const p of Object.values(prod.platforms) as any[]) {
        if (p?.name) platforms.push(p.name);
      }
    }
  }

  const rawVote = prod.voteavg ?? 0;
  const voteAvg = typeof rawVote === "number" ? rawVote : parseFloat(rawVote) || 0;

  return {
    title: prod.name || "",
    pouet_id: id,
    type: prod.type || "",
    release_date: prod.releaseDate || "",
    added_date: prod.addedDate || "",
    groups,
    author: groups[0] || null,
    platforms,
    download: prod.download || "",
    vote_avg: voteAvg,
    popularity: voteAvg,
    release_party: prod?.party?.name || null,
    compo: prod?.compo?.name || null,
    ranked: prod?.rank ?? null,
  };
}

// ── Save ────────────────────────────────────────────────────────────────

function buildMetaPayload(): VideoMeta {
  readForm();
  const m = state.meta || { title: "" };

  // Merge with original header-derived fields (preserve read-only values from original)
  const payload: VideoMeta = { ...m };

  // Carry over technical read-only fields from original sidecar
  if (state.originalMeta) {
    for (const key of ["url", "width", "height", "frameCount", "framerateNum", "framerateDen",
      "pixelFormat", "compression", "audioCodec", "fileSize", "tags"]) {
      if (state.originalMeta[key] !== undefined) {
        (payload as any)[key] = state.originalMeta[key];
      }
    }
  }

  // Set thumbnail keyframe
  if (state.selectedThumbnailFrame !== null) {
    payload.thumbnail_keyframe = state.selectedThumbnailFrame;
  }

  return payload;
}

async function saveMeta(): Promise<void> {
  if (state.saving) return;
  state.saving = true;
  state.saved = false;

  const btn = document.getElementById("studio-save-btn") as HTMLButtonElement;
  const statusEl = document.getElementById("studio-save-status")!;
  if (btn) btn.disabled = true;
  statusEl.textContent = "Building…";
  statusEl.className = "studio-save-status";

  try {
    const payload = buildMetaPayload();
    const json = JSON.stringify(payload, null, 2);

    // Generate the filename
    const metaFilename = (state.url.split("/").pop() || "video.zmbc").replace(/\.zmbc$/i, ".meta.json");

    // Create a download blob
    const blob = new Blob([json], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = metaFilename;
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
    URL.revokeObjectURL(url);

    state.saved = true;
    state.originalMeta = JSON.parse(json); // shallow copy for reset reference
    statusEl.textContent = "✅ Saved — .meta.json downloaded. Place it alongside the .zmbc file on your media server.";
    statusEl.className = "studio-save-status success";
  } catch (e: any) {
    statusEl.textContent = `❌ Error: ${e.message}`;
    statusEl.className = "studio-save-status error";
  } finally {
    state.saving = false;
    if (btn) btn.disabled = false;
  }
}

// ── Event binding ──────────────────────────────────────────────────────

function bindEvents(): void {
  // Pouët search
  const searchInput = document.getElementById("pouet-search-input") as HTMLInputElement;
  const searchBtn = document.getElementById("pouet-search-btn") as HTMLButtonElement;
  const idInput = document.getElementById("pouet-id-input") as HTMLInputElement;
  const idFetchBtn = document.getElementById("pouet-id-fetch-btn") as HTMLButtonElement;

  const doSearch = () => {
    const q = searchInput.value.trim();
    if (q) searchPouet(q);
  };

  searchBtn.addEventListener("click", doSearch);
  searchInput.addEventListener("keydown", (e) => {
    if (e.key === "Enter") doSearch();
  });

  const doFetchId = () => {
    const id = parseInt(idInput.value, 10);
    if (id > 0) fetchPouetById(id);
  };

  idFetchBtn.addEventListener("click", doFetchId);
  idInput.addEventListener("keydown", (e) => {
    if (e.key === "Enter") doFetchId();
  });

  // ── Live preview controls ──────────────────────────────────────────
  const prevBtn = document.getElementById("studio-thumb-prev") as HTMLButtonElement;
  const nextBtn = document.getElementById("studio-thumb-next") as HTMLButtonElement;
  const scrubber = document.getElementById("studio-thumb-scrubber") as HTMLInputElement;
  const selectBtn = document.getElementById("studio-thumb-select-btn") as HTMLButtonElement;

  if (prevBtn) {
    prevBtn.addEventListener("click", () => {
      const fc = state.decoder?.frameCount ?? 0;
      const prev = Math.max(0, state.previewFrame - 1);
      if (prev !== state.previewFrame) showPreviewFrame(prev);
    });
  }

  if (nextBtn) {
    nextBtn.addEventListener("click", () => {
      const fc = state.decoder?.frameCount ?? 0;
      const next = Math.min(fc - 1, state.previewFrame + 1);
      if (next !== state.previewFrame) showPreviewFrame(next);
    });
  }

  if (scrubber) {
    scrubber.addEventListener("input", () => {
      const frame = parseInt(scrubber.value, 10);
      showPreviewFrame(frame);
    });
  }

  if (selectBtn) {
    selectBtn.addEventListener("click", () => {
      const frame = state.previewFrame;
      selectThumbnailFrame(frame);
      // Update status to confirm selection.
      const statusEl = document.getElementById("studio-save-status");
      if (statusEl) {
        statusEl.textContent = `🖼️ Thumbnail set to frame ${frame}`;
        statusEl.className = "studio-save-status success";
      }
    });
  }

  // Auto-search with extracted name on load
  const autoName = extractTitle(state.url);
  if (autoName && !state.originalMeta?.pouet_id) {
    searchInput.value = autoName;
    // Debounced auto-search after a short delay
    setTimeout(() => doSearch(), 500);
  }

  // Save button
  const saveBtn = document.getElementById("studio-save-btn") as HTMLButtonElement;
  saveBtn.addEventListener("click", saveMeta);

  // Reset button
  const resetBtn = document.getElementById("studio-reset-btn") as HTMLButtonElement;
  resetBtn.addEventListener("click", () => {
    if (state.originalMeta) {
      state.meta = JSON.parse(JSON.stringify(state.originalMeta));
    } else {
      state.meta = { title: extractTitle(state.url) };
    }
    populateForm();
    const statusEl = document.getElementById("studio-save-status")!;
    statusEl.textContent = "";
    statusEl.className = "studio-save-status";
  });

  // Auto-save on form changes (after debounce) — real-time preview updated
  document.querySelectorAll(".studio-input, .studio-select").forEach((el) => {
    el.addEventListener("input", () => {
      // Mark as unsaved
      const statusEl = document.getElementById("studio-save-status")!;
      if (state.saved) {
        state.saved = false;
        statusEl.textContent = "🔄 Modified — save to persist";
        statusEl.className = "studio-save-status modified";
      }
    });
    el.addEventListener("change", () => {
      const statusEl = document.getElementById("studio-save-status")!;
      if (state.saved) {
        state.saved = false;
        statusEl.textContent = "🔄 Modified — save to persist";
        statusEl.className = "studio-save-status modified";
      }
    });
  });
}

// ── Cleanup ────────────────────────────────────────────────────────────

function cleanupDecoder(): void {
  if (state.decoder) {
    try { (state.decoder as any).free?.(); } catch { /* ignore */ }
    state.decoder = null;
  }
}

// ── DOM helpers ────────────────────────────────────────────────────────

function setVal(id: string, val: string): void {
  const el = document.getElementById(id) as HTMLInputElement | HTMLSelectElement | null;
  if (el) el.value = val;
}

function getVal(id: string): string {
  const el = document.getElementById(id) as HTMLInputElement | HTMLSelectElement | null;
  return el?.value ?? "";
}

function setText(id: string, text: string): void {
  const el = document.getElementById(id);
  if (el) el.textContent = text;
}

/** Set visibility radio in the form. */
function setVisibility(val: string): void {
  const radio = document.querySelector(
    `#visibility-selector input[value="${val}"]`
  ) as HTMLInputElement | null;
  if (radio) radio.checked = true;
}

/** Read visibility radio from the form. */
function getVisibility(): "public" | "private" | "unlisted" {
  const checked = document.querySelector(
    '#visibility-selector input[name="meta-visibility"]:checked'
  ) as HTMLInputElement | null;
  return (checked?.value as "public" | "private" | "unlisted") || "public";
}


