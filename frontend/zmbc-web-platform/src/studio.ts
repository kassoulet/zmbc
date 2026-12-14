/**
 * Studio view — video metadata editing for .zmbc captures.
 *
 * Route: `#/studio?url=...`
 *
 * Features:
 *   - Load a .zmbc file + existing .meta.json sidecar
 *   - Edit title, description, group, platform, type, release details, popularity
 *   - Pouët API search widget (find and apply production metadata)
 *   - Thumbnail selector: pick one GOP (a thumbgrid cell) — the preview
 *     shows the GOP's thumbgrid cell image, exactly the image the browse
 *     card shows (no video decoding)
 *   - Download updated .meta.json sidecar
 *   - (Future: POST to media server to persist the sidecar)
 *
 * The .meta.json follows the ManifestEntry schema from manifest.ts.
 */

import { TIMEOUT_META_SIDECAR, TIMEOUT_FILE_PROBE, TIMEOUT_S3_PRESIGNED } from "zmbc-web-player-shared/timeouts";
import { formatSize } from "zmbc-web-player-shared/dom-helpers";
import { Decoder, HeaderInfo } from "zmbc-web-player-shared/decoder";
import { pixelFormatLabel, audioLabel, compressionLabel } from "zmbc-web-player-shared/format-helpers";
import { parseMkvHeader } from "zmbc-web-player-shared/mkv-demux";
import { navigate } from "./router";
import { apiFetch, autoLoginStudioEditor, configuredStudioEditor, isAdminUser, requireAuth, renderAuthButton } from "./auth";
import { join, linkBase, mediaBase, uploadEndpoint, apiBase, objectKeyFromUrl } from "./media-base";
import { PouetSearch, type PouetCandidate } from "zmbc-web-player-shared/pouet";
import {
  loadServerThumbgrid,
  type ThumbnailGrid,
} from "zmbc-web-player-shared/thumbnail-grid";

// ── Types ──────────────────────────────────────────────────────────────

/** Shape of a .meta.json sidecar file (subset of ManifestEntry + extras). */
interface VideoMeta {
  title: string;
  tags?: string[];
  group?: string;
  /** All credited groups (e.g. ["Fairlight", "TRSI"]). */
  groups?: string[];
  /** Legacy single platform (first of `platforms`). */
  platform?: string;
  /** All target platforms (e.g. ["MS-DOS", "Amiga"]). */
  platforms?: string[];
  type?: string;
  releaseDate?: string;
  releaseParty?: string;
  compo?: string;
  ranked?: number;
  /** Competition-result status (pouët codes 97/98/99): "disqualified",
   *  "n/a", or "not shown". Mutually exclusive with `ranked`. */
  rankStatus?: "disqualified" | "n/a" | "not shown";
  popularity?: number;
  thumbnail?: string;
  /** Keyframe index used for thumbnail (optional, for regeneration). */
  thumbnail_keyframe?: number;
  /** GOP (thumbgrid cell) used for the thumbnail — the selector now picks
   *  a GOP, not an exact frame; `thumbnail_keyframe` is kept in sync with
   *  the GOP's first frame for older consumers. */
  thumbnail_gop?: number;
  /** Visibility: "public" (default), "private", or "unlisted". */
  visibility?: "public" | "private" | "unlisted";
  /** Pouët ID for provenance. */
  pouet_id?: number;
  /** Editor attribution — SceneID user who saved this sidecar (studio
   *  install only, from the build-time ZMBC_STUDIO_EDITOR config). */
  edited_by?: { provider: "sceneid"; id: string; name?: string; username?: string };
  /** Display name of the user who owns/uploaded the video — the identity
   *  "private" visibility gates on. Stamped by the studio editor and shown
   *  on the watch page. */
  uploader?: string;
  /** Any extra fields from manifest (width, height, etc.) are read-only. */
  [key: string]: unknown;
}

// ── State ──────────────────────────────────────────────────────────────

interface StudioState {
  url: string;
  header: HeaderInfo | null;
  decoder: Decoder | null;
  originalMeta: VideoMeta | null;   // as loaded from .meta.json
  meta: VideoMeta | null;           // current edited values
  /** Selected GOP (thumbgrid cell). */
  selectedThumbnailGop: number | null;
  /** Current GOP shown in the thumbnail preview. */
  previewGop: number;
  /** Shared Pouët search instance. */
  pouet: PouetSearch;
  saving: boolean;
  saved: boolean;
}

let state: StudioState = {
  url: "",
  header: null,
  decoder: null,
  originalMeta: null,
  meta: null,
  selectedThumbnailGop: null,
  previewGop: 0,
  pouet: new PouetSearch(applyPouetCandidate),
  saving: false,
  saved: false,
};

// ── GOP layout (thumbgrid geometry) ────────────────────────────────────

/** Per-GOP layout of the source, derived from the ZIDX index / header.
 *  The thumbgrid holds one cell per SAMPLED GOP (≤ 64 cells; beyond 64
 *  GOPs every Nth keyframe is kept — see `ThumbnailGrid.gopStride`), so
 *  selecting a GOP maps to the cell that shows its sampled keyframe. */
interface GopLayout {
  gopCount: number;
  /** Frames in each GOP (real ZIDX counts, or even distribution). */
  counts: number[];
  /** Absolute first-frame index of each GOP (its keyframe). */
  startFrames: number[];
}

/** Current GOP layout, computed once the decoder is loaded. */
let _gopLayout: GopLayout | null = null;

/** Frame and GOP counts of the catalogued rendition, when it is an AV1 `.mkv`:
 *  the container has no ZIDX index to count them from, and the studio mounts
 *  before the catalog row is read, so `loadMkvHeader` picks them up later. */
let _renditionFrameCount = 0;
let _renditionGopCount = 0;

/** Loaded server thumbgrid (optional grid-strip picker). */
let _thumbGrid: ThumbnailGrid | null = null;

/** Whether the grid URL has been probed (loaded OR confirmed absent).
 *  Distinguishes "still loading" from "no grid file" so the preview can
 *  show the right placeholder. */
let _thumbGridLoaded = false;

/** True while a queued regeneration is being rendered server-side: the strip
 *  shows a spinner, not the (missing or still-stale) sheet, until a grid
 *  actually arrives. */
let _thumbGridPending = false;

/** Cache-buster appended to the grid URL while pending. The sync service
 *  rewrites the same object key, so a plain reload can answer with the old
 *  AVIF from the browser or the edge cache — and an old sheet would look like
 *  a successful regeneration. 0 = no buster. */
let _thumbGridBust = 0;

/** Bumped by every regeneration request and by teardown, so a poll loop that
 *  is still sleeping knows it has been superseded and stops. */
let _thumbGridPollToken = 0;

/** Re-read delays after a regeneration is queued: ~90 s in total. The sync
 *  service answers its queue every few seconds, so most grids land on the
 *  first or second attempt; the tail covers a large video's AVIF render or a
 *  busy poll. */
const THUMBGRID_POLL_DELAYS_MS = [2000, 5000, 10_000, 20_000, 30_000, 30_000];

/**
 * Compute the per-GOP layout from the decoder's ZIDX index (most faithful:
 * real per-GOP frame counts) with the header's `gop_count` as the count
 * fallback, then even distribution of `frameCount` as a last resort.
 */
function computeGopLayout(
  decoder: Decoder | null,
  header: HeaderInfo,
  frameCount: number,
): GopLayout {
  // An AV1 `.mkv` has no ZIDX to read counts from: `null` here means the
  // distribution below takes over, off the catalog's GOP count.
  const idxCounts = decoder ? decoder.footerIndex.map((e) => e.frame_count ?? 0) : [];
  const allKnown =
    idxCounts.length > 0 && idxCounts.every((c) => c > 0);
  // The ZIDX index is authoritative: it enumerates exactly the GOPs on
  // disk. The header's `gop_count` is only a back-patched copy and can be
  // bogus on legacy flat files (the 3 reserved bytes pre-date the field),
  // so it is a fallback — and must at least be sane (a GOP cannot hold
  // zero frames, so gop_count > frameCount is impossible).
  let gopCount: number;
  if (idxCounts.length > 0) {
    gopCount = idxCounts.length;
  } else {
    // A rendition's frame count comes from the catalog and may still be
    // unknown while its GOP count is known: a GOP count with no frames to
    // check it against is still usable, so do not discard it.
    const hc = header.gop_count;
    gopCount = hc > 0 && (frameCount === 0 || hc <= frameCount) ? hc : 0;
  }
  let counts: number[];
  if (allKnown && idxCounts.reduce((a, b) => a + b, 0) === frameCount) {
    counts = idxCounts;
  } else {
    if (gopCount < 1) gopCount = frameCount > 0 ? Math.max(1, Math.ceil(frameCount / 256)) : 1;
    const base = Math.floor(frameCount / gopCount);
    const rem = frameCount % gopCount;
    counts = [];
    for (let i = 0; i < gopCount; i++) {
      counts.push(base + (i < rem ? 1 : 0));
    }
  }
  const startFrames: number[] = [];
  let acc = 0;
  for (const c of counts) {
    startFrames.push(acc);
    acc += c;
  }
  return { gopCount, counts, startFrames };
}

/** Absolute frame of a GOP's keyframe (first frame of the GOP). */
function gopStartFrame(gop: number): number {
  if (!_gopLayout) return 0;
  const g = Math.max(0, Math.min(_gopLayout.gopCount - 1, Math.round(gop)));
  return _gopLayout.startFrames[g] ?? 0;
}

/** Index of the GOP containing `frame`. */
function gopForFrame(frame: number): number {
  if (!_gopLayout) return 0;
  const { gopCount, counts, startFrames } = _gopLayout;
  for (let i = 0; i < gopCount; i++) {
    if (frame < startFrames[i] + counts[i]) return i;
  }
  return gopCount - 1;
}

// ── Save-target trust ──────────────────────────────────────────────────

/** Origins the studio may load a video from: the site itself and the
 *  configured media / link bases. */
function trustedMediaOrigins(): Set<string> {
  const origins = new Set<string>([window.location.origin]);
  for (const base of [mediaBase(), linkBase()]) {
    if (!base) continue;
    try {
      origins.add(new URL(base, window.location.href).origin);
    } catch {
      /* malformed base — ignore */
    }
  }
  return origins;
}

/** The `.meta.json` file name Save writes for `url`, or null when `url` is
 *  not a `.zmbc` served from a trusted origin.
 *
 *  Save uploads `<stem>.meta.json` by file name, so the studio must only
 *  ever edit the video it actually loaded from the catalog's own storage.
 *  A crafted `#/studio?url=https://evil.example/<victim>.zmbc` used to load
 *  the attacker's video and sidecar (prefilling the form with the
 *  attacker's metadata) while Save targeted the victim's `.meta.json`. */
export function studioMetaFilename(url: string): string | null {
  let u: URL;
  try {
    u = new URL(url, window.location.href);
  } catch {
    return null;
  }
  if (u.protocol !== "https:" && u.protocol !== "http:") return null;
  if (!trustedMediaOrigins().has(u.origin)) return null;
  const file = decodeURIComponent(u.pathname.split("/").pop() || "");
  if (!/^[A-Za-z0-9][A-Za-z0-9._-]*\.(zmbc|mkv)$/i.test(file)) return null;
  return file.replace(/\.(zmbc|mkv)$/i, ".meta.json");
}

/** Why the studio will not edit `url`, in the words the page shows — or null
 *  when it will.
 *
 *  Two different refusals used to wear one message, and the one a catalogue
 *  link hits most often was the wrong one: an AV1 + Opus rendition
 *  (`media_type: "av1_mkv"`) *is* hosted here, so "not hosted on this site"
 *  sent the reader looking for a hosting problem that was not there. A
 *  `.mkv` is editable now — the header comes from the container itself (see
 *  `loadMkvHeader`) instead of the `.zmbc` decoder. */
export function studioRefusal(url: string): string | null {
  let u: URL;
  try {
    u = new URL(url, window.location.href);
  } catch {
    return "The studio only edits videos hosted on this site.";
  }
  if (
    (u.protocol !== "https:" && u.protocol !== "http:") ||
    !trustedMediaOrigins().has(u.origin)
  ) {
    return "The studio only edits videos hosted on this site.";
  }
  if (studioMetaFilename(url)) return null;
  return "The studio only edits .zmbc captures and AV1 .mkv renditions.";
}

/** Whether `url` names an AV1 + Opus rendition rather than a `.zmbc`. */
export function isMkvUrl(url: string): boolean {
  try {
    return /\.mkv$/i.test(new URL(url, window.location.href).pathname);
  } catch {
    return /\.mkv([?#]|$)/i.test(url);
  }
}

/** Bytes read from a rendition's head: enough for `Info`, `Tracks` and the
 *  first `Cluster`, the same window the player and the upload check use. */
const MKV_HEAD_BYTES = 256 * 1024;

/**
 * Header for an AV1 + Opus rendition, read from the container itself.
 *
 * The studio used to be `.zmbc`-only because its header came out of the wasm
 * decoder. Everything the form and the thumbnail picker need — geometry, frame
 * rate, the audio track — is in the MKV's own `Info`/`Tracks`, so one ranged
 * read of the head is enough. There is no ZIDX here: the GOP count comes from
 * the catalog row (`<stem>.meta.json` need not exist), which is also what the
 * browse card counts cells from.
 */
async function loadMkvHeader(url: string): Promise<HeaderInfo> {
  const response = await fetch(url, {
    headers: { Range: `bytes=0-${MKV_HEAD_BYTES - 1}` },
    signal: AbortSignal.timeout(TIMEOUT_FILE_PROBE),
  });
  if (!response.ok) {
    throw new Error(`HTTP ${response.status} reading the rendition's head`);
  }
  // A server that ignored the Range would make this read the whole 400 MB
  // rendition into memory to find the header.
  if (response.status !== 206) {
    throw new Error(
      `the media server ignored the Range request (HTTP ${response.status}) — ` +
        "cannot read the rendition's head without downloading the file",
    );
  }
  const bytes = new Uint8Array(await response.arrayBuffer());
  const total = /[/](\d+)\s*$/.exec(response.headers.get("Content-Range") || "");
  const header = parseMkvHeader(bytes, total ? Number(total[1]) : bytes.length);

  const video = header.video;
  if (!video) throw new Error("the rendition carries no video track");
  const frameNs = video.defaultDurationNs ?? 0;
  const fps = frameNs > 0 ? 1e9 / frameNs : 0;
  // A whole rate reads as `70/1`; anything else keeps its thousandth, so a
  // 29.97 rendition does not round to 30 and start reporting a wrong duration.
  const whole = Math.round(fps);
  const exact = fps > 0 && Math.abs(fps - whole) < 1e-6;
  return {
    width: video.width,
    height: video.height,
    framerate_num: fps > 0 ? (exact ? whole : Math.round(fps * 1000)) : 0,
    framerate_den: fps > 0 ? (exact ? 1 : 1000) : 1,
    // The container carries no pixel-format or compression code; the admin
    // row says "AV1" from `isMkvUrl` rather than decoding these zeros.
    pixel_format: 0,
    compression: 0,
    // 2 = Opus in the `.zmbc` header vocabulary, which is what the audio row
    // and the watch page label with.
    audio_codec: header.audio ? 2 : 0,
    audio_channels: header.audio?.channels ?? 0,
    audio_sample_rate: header.audio?.sampleRateHz ?? 0,
    audio_bits_per_sample: 16,
    flags: 0,
    frame_count: _renditionFrameCount,
    gop_count: _renditionGopCount,
    display_aspect_ratio: 0,
  };
}

// ── Render entry point ─────────────────────────────────────────────────

export async function renderStudio(container: HTMLElement, url: string): Promise<void> {
  state.url = url;
  state.saved = false;

  // Studio install auto-login: when a build-time editor identity is
  // configured (deploy/studio ZMBC_STUDIO_EDITOR), mint its mock session so
  // the auth gate below passes without the sign-in modal and saves carry
  // the editor's identity. No-op on every other deployment.
  await autoLoginStudioEditor();

  // Auth gate: require sign-in before editing metadata
  const allowed = await requireAuth(container, "edit video metadata");
  if (!allowed) {
    container.innerHTML = GUEST_TEMPLATE;
    document.getElementById("studio-guest-back")?.addEventListener("click", () => {
      navigate("/");
    });
    document.getElementById("studio-guest-signin")?.addEventListener("click", async () => {
      const { showAuthModal } = await import("./auth");
      const user = await showAuthModal(container);
      if (user) {
        // Re-render with full studio
        renderStudio(container, url);
      }
    });
    return;
  }

  // Only `.zmbc` captures hosted by this deployment can be edited (see
  // `studioMetaFilename`) — refuse before loading anything, and say which
  // refusal it is: "not hosted here" and "an AV1 rendition" were one message.
  const refusal = studioRefusal(url);
  if (refusal) {
    container.innerHTML = `<div class="studio-page"><div class="studio-status error">${refusal}</div></div>`;
    return;
  }

  // Register cleanup so main.ts can free WASM memory on route change
  (container as any).__studioCleanup = cleanupDecoder;

  // How the file was encoded is operator detail: the studio can open any
  // hosted video, so those rows stay hidden unless this session is an admin.
  _isAdmin = await isAdminUser();

  container.innerHTML = TEMPLATE;

  // Render auth button in header
  const authBtnContainer = document.getElementById("studio-auth-btn");
  if (authBtnContainer) {
    renderAuthButton(authBtnContainer);
  }

  // Back button
  document.getElementById("studio-back")!.addEventListener("click", () => {
    navigate("/");
  });

  const statusEl = document.getElementById("studio-status")!;
  statusEl.textContent = "Loading video…";

  try {
    // 1. Header. A `.zmbc` is read through the wasm decoder, which also yields
    //    the ZIDX per-GOP counts; an AV1 `.mkv` is read from the container's
    //    own `Info`/`Tracks`, which is all the form and the picker need.
    if (isMkvUrl(url)) {
      state.header = await loadMkvHeader(url);
    } else {
      const decoder = new Decoder();
      state.decoder = decoder;
      await decoder.initWasm();
      state.header = await decoder.loadStreaming(url);
    }

    // 2. Load existing metadata from catalog API (or sidecar fallback)
    await loadMetaFromCatalog();

    // The rendition's frame and GOP counts live in the catalog row, read after
    // its header: hand them over so the info card and the picker agree.
    if (isMkvUrl(url) && state.header) {
      state.header.frame_count = _renditionFrameCount;
      state.header.gop_count = _renditionGopCount;
    }

    // 3. Populate the form
    populateForm();

    // 4. Set up Pouët search with bound events
    state.pouet.bindEvents();

    // Auto-search with extracted name on load
    const autoName = extractTitle(state.url);
    if (autoName && !state.originalMeta?.pouet_id) {
      const searchInput = document.getElementById("pouet-search-input") as HTMLInputElement | null;
      if (searchInput) {
        searchInput.value = autoName;
        // Track the timer so cleanupDecoder can cancel it if a later init
        // step throws — otherwise it fires on detached DOM after teardown.
        _autoSearchTimer = setTimeout(() => state.pouet.search(autoName), 500);
      }
    }

    // 5. Show video info card
    renderVideoInfo();

    // 6. Set up the thumbnail preview (GOP cell display + grid strip)
    setupLivePreview();

    statusEl.textContent = "Ready";
    statusEl.className = "studio-status ready";
  } catch (e: any) {
    // Free the decoder immediately on the error path — the studio can't
    // recover from a load failure, so don't hold the full-file wasm buffer
    // until route change (wasm-bindgen objects aren't GC'd by JS).
    cleanupDecoder();
    statusEl.textContent = `Error: ${e.message}`;
    statusEl.className = "studio-status error";
    return;
  }

  // Bind events
  bindEvents();

  // Show the "Watch now" button immediately — users land here right after an
  // upload, and should be able to jump straight to the web player (watch
  // page) without having to save metadata first.
  updateWatchButton();
}

// ── Template ───────────────────────────────────────────────────────────

/** Guest template shown when auth is required but user is not signed in. */
const GUEST_TEMPLATE = `
<div class="studio">
  <header class="studio-header">
    <button id="studio-guest-back" class="back-btn" aria-label="Back">←</button>
    <span class="logo-3d">lowres</span>
    <span class="studio-title">Studio</span>
    <span class="studio-status">Sign in required</span>
    <nav class="studio-nav">
      <div id="settings-slot"></div>
    </nav>
  </header>
  <div class="studio-content">
    <div class="auth-guest-card">
      <div class="auth-guest-icon">🔐</div>
      <h2 class="auth-guest-title">Sign in to edit metadata</h2>
      <p class="auth-guest-text">The Studio lets you edit video metadata, search Pouët, and pick thumbnails. Please sign in to get started.</p>
      <button id="studio-guest-signin" class="auth-btn auth-btn-primary auth-btn-lg">
        🔑 Sign in with SceneID (Mock)
      </button>
    </div>
  </div>
</div>
`;

const TEMPLATE = `
<div class="studio">
  <header class="studio-header">
    <button id="studio-back" class="back-btn" aria-label="Back">←</button>
    <span class="logo-3d">lowres</span>
    <span class="studio-title">Studio</span>
    <span id="studio-status" class="studio-status">Loading…</span>
    <nav class="studio-nav">
      <div id="studio-auth-btn"></div>
      <div id="settings-slot"></div>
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
                  <option value="public">🌐 Public</option>
                  <option value="unlisted">🔗 Unlisted</option>
                  <option value="private">🔒 Private</option>
                </select>
                <p class="studio-field-hint" id="visibility-hint">Shown to everyone on the browse page</p>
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
                  <p class="studio-field-hint" id="rank-status-hint" hidden></p>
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
            <div class="studio-info-row" data-admin-only hidden>
              <span class="studio-info-label">Pixel Format</span>
              <span class="studio-info-value" id="info-pixel-format">—</span>
            </div>
            <div class="studio-info-row" data-admin-only hidden>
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
            <div class="studio-info-row" data-admin-only hidden>
              <span class="studio-info-label">Encoding report</span>
              <span class="studio-info-value" id="info-report">—</span>
            </div>
          </div>
        </section>

        <!-- Thumbnail Selector -->
        <section class="studio-card">
          <div class="studio-card-header">
            <span>🖼️</span>
            <span class="fw-semibold">Thumbnail</span>
            <span class="studio-badge-readonly">pick one GOP (grid cell)</span>
          </div>
          <div class="studio-card-body">
            <!-- Selected GOP thumbnail: the thumbgrid cell image for the
                 current GOP (identical to the browse card). Shown via CSS
                 background-position crop of the server thumbgrid — no
                 video decoding. -->
            <div class="studio-thumb-preview">
              <div id="studio-thumb-cell" class="studio-thumb-cell" role="img"
                   aria-label="Selected GOP thumbnail"></div>
            </div>

            <!-- GOP nav (no frame scrubber — selection is by GOP only) -->
            <div class="studio-thumb-nav">
              <button id="studio-thumb-prev" class="studio-btn studio-btn-small" title="Previous GOP">◀</button>
              <span id="studio-thumb-gop-label" class="studio-thumb-gop-label">GOP 0 / 0</span>
              <button id="studio-thumb-next" class="studio-btn studio-btn-small" title="Next GOP">▶</button>
            </div>

            <!-- Thumbgrid strip picker: click a cell to select its GOP.
                 Hidden until the grid loads (or when unavailable). -->
            <div class="studio-thumb-grid" id="studio-thumb-grid" style="display:none"
                 title="Click a cell to choose that GOP as the thumbnail"></div>

            <!-- Select button -->
            <button id="studio-thumb-select-btn" class="studio-btn studio-btn-primary studio-btn-full">
              📷 Select Current GOP as Thumbnail
            </button>

            <!-- Regenerate thumbgrid (only when missing) -->
            <button id="studio-thumb-regen-btn" class="studio-btn studio-btn-outline studio-btn-full" style="display:none">
              🔄 Regenerate thumbgrid
            </button>

            <!-- Current selected thumbnail preview -->
            <div id="thumbnail-current" class="thumbnail-current" style="display:none">
              <div class="thumbnail-placeholder">No thumbnail selected</div>
            </div>


          </div>
        </section>
      </div>
    </div>

    <!-- ── Action Bar ── -->
    <div class="studio-actions">
      <button id="studio-save-btn" class="studio-btn studio-btn-primary studio-btn-lg">
        💾 Update
      </button>
      <button id="studio-watch-btn" type="button" class="studio-btn studio-btn-watch studio-btn-lg" style="display:none">
        ▶ Watch now
      </button>
      <span id="studio-save-status" class="studio-save-status"></span>
      <button id="studio-reset-btn" class="studio-btn studio-btn-outline">Reset</button>
    </div>

    <!-- ── Toast Notification ── -->
    <div id="studio-toast" class="toast" role="alert" aria-live="polite"></div>
  </div>
</div>
`;

// ── Meta loading via Worker API ────────────────────────────────────────

async function loadMetaFromCatalog(): Promise<void> {
  // Extract object key from the .zmbc URL
  const fullKey = objectKeyFromUrl(state.url);
  
  const api = apiBase();
  if (api) {
    try {
      // Fetch from Worker catalog API. The cookie goes with it: a video the
      // public catalog hides (private) still prefills for its uploader or an
      // admin, and that answer is only given to a request that carries the
      // session.
      const resp = await fetch(`${api}/api/catalog?key=${encodeURIComponent(fullKey)}&limit=1`, {
        credentials: "include",
        signal: AbortSignal.timeout(TIMEOUT_META_SIDECAR),
      });
      if (resp.ok) {
        const data = await resp.json();
        if (data.entries && data.entries.length > 0) {
          const entry = data.entries[0];
          // Convert Worker catalog entry to VideoMeta
          state.originalMeta = {
            title: entry.title,
            description: entry.description,
            tags: entry.tags,
            group: entry.group_name,
            groups: entry.groups,
            platform: entry.platform,
            platforms: entry.platforms,
            type: entry.type,
            releaseDate: entry.release_date,
            releaseParty: entry.release_party,
            compo: entry.compo,
            ranked: entry.ranked,
            rankStatus: entry.rank_status as "disqualified" | "n/a" | "not shown" | undefined,
            popularity: entry.popularity,
            visibility: entry.visibility as "public" | "private" | "unlisted",
            pouet_id: entry.pouet_id,
            uploader: entry.uploader,
            thumbnail_gop: entry.thumbnail_gop,
            thumbnail_keyframe: entry.thumbnail_keyframe,
            thumbnail: entry.thumbnail,
          };
          state.meta = JSON.parse(JSON.stringify(state.originalMeta));
          // What the picker needs from an AV1 rendition: it has no ZIDX to
          // count GOPs, and its frame count may be null in the row.
          _renditionFrameCount = Number(entry.frame_count ?? 0) || 0;
          _renditionGopCount = Number(entry.gop_count ?? 0) || 0;
          return;
        }
      }
    } catch (err) {
      console.warn("Worker catalog API failed, falling back to sidecar:", err);
    }
  }
  
  // Fallback to .meta.json sidecar (local dev, legacy)
  const metaUrl = state.url.replace(/\.zmbc(?:\?.*)?$/, ".meta.json");
  try {
    const resp = await fetch(metaUrl, { signal: AbortSignal.timeout(TIMEOUT_META_SIDECAR) });
    if (resp.ok) {
      state.originalMeta = (await resp.json()) as VideoMeta;
      state.meta = JSON.parse(JSON.stringify(state.originalMeta));
    } else {
      state.meta = { title: extractTitle(state.url) };
    }
  } catch {
    state.meta = { title: extractTitle(state.url) };
  }
}

function extractTitle(url: string): string {
  const raw = url.split("/").pop() || url;
  try {
    return decodeURIComponent(raw).replace(/\.(zmbc|mkv)$/i, "");
  } catch {
    return raw.replace(/\.(zmbc|mkv)$/i, "");
  }
}

// ── Form population ────────────────────────────────────────────────────

function populateForm(): void {
  const m = state.meta;
  if (!m) return;

  setVal("meta-title", m.title || "");
  setVal("meta-type", m.type || "");
  setVal("meta-group", m.groups?.join(", ") || m.group || "");
  setVal("meta-platform", m.platforms?.join(", ") || m.platform || "");
  setVisibility(m.visibility || "public");
  setVal("meta-release-date", m.releaseDate || "");
  setVal("meta-release-party", m.releaseParty || "");
  setVal("meta-compo", m.compo || "");
  // Legacy sidecars stored the pouët result CODE in `ranked` (real pouët
  // ranks are 1–96; 97/98/99 are the disqualified / n/a / not-shown codes).
  // Normalize to rankStatus so the form shows the status, never a bogus
  // "97" — the next save persists the clean form.
  const rankCode = m.ranked != null ? Number(m.ranked) : NaN;
  if (rankCode === 97) { m.rankStatus = "disqualified"; m.ranked = undefined; }
  else if (rankCode === 98) { m.rankStatus = "n/a"; m.ranked = undefined; }
  else if (rankCode === 99) { m.rankStatus = "not shown"; m.ranked = undefined; }
  if (m.ranked != null) setVal("meta-ranked", String(m.ranked));
  if (m.popularity != null) setVal("meta-popularity", String(m.popularity));
  updateRankStatusHint();
}

/** Reflect the pouët compo-result status in the Rank field: show the status
 *  as a hint line and keep the numeric input empty (a disqualified / not
 *  shown production has no rank). Hidden once the user types a real rank. */
function updateRankStatusHint(): void {
  const hint = document.getElementById("rank-status-hint") as HTMLElement | null;
  if (!hint) return;
  const status = state.meta?.rankStatus;
  if (status === "disqualified") {
    hint.textContent = "Disqualified from the compo — no rank";
    hint.hidden = false;
  } else if (status === "not shown") {
    hint.textContent = "Not shown at the party — no rank";
    hint.hidden = false;
  } else if (status === "n/a") {
    hint.textContent = "Not applicable — no rank";
    hint.hidden = false;
  } else {
    hint.hidden = true;
  }
}

/** Read form values back into state.meta. */
function readForm(): VideoMeta {
  if (!state.meta) state.meta = { title: "" };
  const m = state.meta;
  m.title = getVal("meta-title") || m.title;
  m.type = getVal("meta-type") || undefined;
  // The group field is comma-separated in the UI; keep the legacy single
  // `group` in sync with the first entry for older consumers.
  const groups = getVal("meta-group")
    .split(",")
    .map((g) => g.trim())
    .filter(Boolean);
  m.groups = groups.length > 0 ? groups : undefined;
  m.group = m.groups?.[0] || undefined;
  // The platform field is comma-separated in the UI; keep the legacy single
  // `platform` in sync with the first entry for older consumers.
  const platforms = getVal("meta-platform")
    .split(",")
    .map((p) => p.trim())
    .filter(Boolean);
  m.platforms = platforms.length > 0 ? platforms : undefined;
  m.platform = m.platforms?.[0] || undefined;
  m.visibility = getVisibility();
  m.releaseDate = getVal("meta-release-date") || undefined;
  m.releaseParty = getVal("meta-release-party") || undefined;
  m.compo = getVal("meta-compo") || undefined;
  const ranked = getVal("meta-ranked");
  if (ranked) {
    m.ranked = parseInt(ranked, 10);
    // A manually-typed rank supersedes a pouët result status (an entry can
    // be DQ'd at one party yet place at another).
    delete m.rankStatus;
  } else {
    m.ranked = undefined;
  }
  const popularity = getVal("meta-popularity");
  m.popularity = popularity ? parseFloat(popularity) : undefined;
  return m;
}

// ── Video info ─────────────────────────────────────────────────────────

/** Whether this session may see how the video was encoded (pixel format,
 *  compression, and the report whose settings and per-GOP detail describe
 *  the encode). Resolved once per studio load; false until it is. */
let _isAdmin = false;

function renderVideoInfo(): void {
  const h = state.header;
  if (!h) return;

  for (const row of document.querySelectorAll<HTMLElement>("#video-info-body [data-admin-only]")) {
    row.hidden = !_isAdmin;
  }

  setText("info-resolution", `${h.width} × ${h.height}`);
  setText("info-frames", String(state.decoder?.frameCount ?? (_renditionFrameCount || "?")));

  const fps = h.framerate_num / h.framerate_den;
  setText("info-framerate", `${h.framerate_num}/${h.framerate_den} (${fps.toFixed(4)} Hz)`);

  // A rendition has no `.zmbc` format/compression code to label: say what the
  // container is rather than printing the zeros that stand in for them.
  setText("info-pixel-format", isMkvUrl(state.url) ? "AV1" : pixelFormatLabel(h.pixel_format));
  setText("info-compression", isMkvUrl(state.url) ? "—" : compressionLabel(h.compression));
  setText("info-audio", audioLabel(h.audio_codec));
  renderReportLink();

  // File size via fetch Content-Length (best-effort)
  fetch(state.url, { method: "HEAD", signal: AbortSignal.timeout(TIMEOUT_FILE_PROBE) })
    .then((resp) => {
      const len = resp.headers.get("Content-Length");
      if (len) setText("info-file-size", formatSize(parseInt(len, 10)));
    })
    .catch(() => {});
}

/**
 * The encoding report's URL for a video URL: the sibling `<stem>.report.json`,
 * written by the upload page. `null` when the URL is not a `.zmbc`.
 *
 * A query string or fragment is carried over, so a video served with one
 * resolves to a report served the same way.
 */
export function encodingReportUrl(videoUrl: string): string | null {
  const reportUrl = videoUrl.replace(/\.zmbc([?#].*)?$/i, ".report.json$1");
  return reportUrl === videoUrl ? null : reportUrl;
}

/**
 * The Video Info card's link to the encoding report, when there is one.
 * Linked rather than fetched: the report is up to a few hundred KB of per-GOP
 * detail and the studio has no use for it inline. A dropped-in file or an
 * older upload may have none — a missing one simply 404s.
 */
function renderReportLink(): void {
  const el = document.getElementById("info-report");
  if (!el) return;

  const reportUrl = encodingReportUrl(state.url);
  if (!reportUrl) {
    el.textContent = "—";
    return;
  }

  const link = document.createElement("a");
  link.href = reportUrl;
  link.target = "_blank";
  link.rel = "noopener";
  link.textContent = "report.json";
  el.textContent = "";
  el.appendChild(link);
}

// ── Thumbnail preview ────────────────────────────────────────────────

/** Show one GOP's thumbnail (its thumbgrid cell) in the preview area.
 *
 *  The cell is the same image the browse card shows for that GOP — cropped
 *  from the server thumbgrid via CSS `background-position`, so NO video
 *  decoding happens (the streaming decoder is never re-entered from the
 *  thumbnail picker — the watch.ts preview-race bug class can't occur).
 *  Falls back to a placeholder while the grid loads or when no grid file
 *  exists.
 */
function showPreviewGop(gop: number): void {
  const cellEl = document.getElementById("studio-thumb-cell");
  if (!cellEl || !_gopLayout) return;

  const gopCount = _gopLayout.gopCount;
  if (gopCount < 1) return;

  const g = Math.max(0, Math.min(gopCount - 1, Math.round(gop)));
  state.previewGop = g;

  const grid = _thumbGrid;
  if (grid && grid.thumbCount > 0) {
    // Crop the GOP's cell out of the contact sheet (same percent-based
    // positioning the browse cards use — see thumbgridCellPosition).
    const cell = cellForGop(grid, g);
    const col = cell % grid.cols;
    const row = Math.floor(cell / grid.cols);
    cellEl.style.setProperty("background-image", `url("${encodeURI(grid.dataUrl)}")`);
    cellEl.style.backgroundSize = `${grid.cols * 100}% ${grid.rows * 100}%`;
    cellEl.style.backgroundPosition =
      `${grid.cols > 1 ? (col / (grid.cols - 1)) * 100 : 0}% ` +
      `${grid.rows > 1 ? (row / (grid.rows - 1)) * 100 : 0}%`;
    cellEl.textContent = "";
  } else {
    // No grid (yet): clear the crop and show a placeholder instead.
    cellEl.style.backgroundImage = "";
    cellEl.textContent = _thumbGridLoaded ? "No thumbgrid available" : "Loading thumbgrid…";
  }

  // Update label — GOP only, no frame position (selection is by GOP).
  const label = document.getElementById("studio-thumb-gop-label");
  if (label) label.textContent = `GOP ${g + 1} / ${gopCount}`;

  // Sync the grid-strip selection highlight
  updateGridStripHighlight(g);
}

// ── Live preview setup ─────────────────────────────────────────────────

function setupLivePreview(): void {
  const header = state.header;
  if (!header) return;

  // A `.zmbc` counts its frames in the decoder; a rendition is counted by its
  // catalog row, which `loadMetaFromCatalog` has already read.
  const frameCount = state.decoder?.frameCount ?? _renditionFrameCount;
  if (!state.decoder && frameCount === 0 && _renditionGopCount === 0) return;

  _gopLayout = computeGopLayout(state.decoder, header, frameCount);
  const gopCount = _gopLayout.gopCount;

  // Restore the saved selection — GOP preferred (it maps 1:1 to a thumbgrid
  // cell); legacy `thumbnail_keyframe` resolves to its containing GOP.
  let initialGop = 0;
  const metaGop = state.meta?.thumbnail_gop;
  if (typeof metaGop === "number" && metaGop >= 0 && Number.isFinite(metaGop)) {
    initialGop = Math.min(Math.round(metaGop), gopCount - 1);
  } else {
    const metaFrame = state.meta?.thumbnail_keyframe;
    if (typeof metaFrame === "number" && metaFrame >= 0 && Number.isFinite(metaFrame)) {
      initialGop = gopForFrame(metaFrame);
    }
  }
  state.previewGop = initialGop;
  state.selectedThumbnailGop = initialGop;

  // Show the initial GOP's cell (placeholder until the grid loads) and
  // update the selected-thumbnail display.
  showPreviewGop(initialGop);
  updateSelectedThumbnailDisplay();
  setupThumbgridStrip();
}

/** Mark a GOP as the selected thumbnail and update the display. */
function selectThumbnailGop(gop: number): void {
  if (!_gopLayout) return;
  const g = Math.max(0, Math.min(_gopLayout.gopCount - 1, Math.round(gop)));
  state.selectedThumbnailGop = g;
  updateSelectedThumbnailDisplay();
  updateGridStripHighlight(g);
}

/** Refresh the "selected thumbnail" display badge. */
function updateSelectedThumbnailDisplay(): void {
  const currentEl = document.getElementById("thumbnail-current");
  if (!currentEl) return;

  const selectedGop = state.selectedThumbnailGop;

  if (selectedGop !== null) {
    currentEl.style.display = "block";
    currentEl.innerHTML = `
      <div class="thumbnail-current-header">
        <span class="thumbnail-current-badge">Selected: GOP #${selectedGop}</span>
      </div>
      <div class="thumbnail-current-placeholder">✓ GOP ${selectedGop} picked</div>
    `;
  } else {
    currentEl.style.display = "none";
    currentEl.innerHTML = `<div class="thumbnail-placeholder">No thumbnail selected</div>`;
  }
}

// ── Thumbgrid strip picker ────────────────────────────────────────────

/** The thumbgrid URL: the sidecar `thumbnail`, else the conventional
 *  `<stem>-thumbgrid.avif` next to the video. Null when unknown. */
function deriveThumbgridUrl(): string | null {
  // Catalog `thumbnail` is a bucket-relative key and `state.url` may be
  // root-relative: resolve against the media base, or the SPA origin (which
  // answers with the browse page) would be fetched instead of the object store.
  if (typeof state.meta?.thumbnail === "string" && state.meta.thumbnail) {
    return join(mediaBase(), state.meta.thumbnail);
  }
  const derived = state.url.replace(/\.(zmbc|mkv)(?:[?#].*)?$/, "-thumbgrid.avif");
  return derived !== state.url ? join(mediaBase(), derived) : null;
}

/** Cell index whose sampled keyframe represents `gop` (GOP → cell: the
 *  stride-sampled cell is floor(gop/stride), clamped to the sheet). */
function cellForGop(grid: ThumbnailGrid, gop: number): number {
  const stride = grid.gopStride ?? 1;
  return Math.max(0, Math.min(grid.thumbCount - 1, Math.floor(gop / stride)));
}

/** GOP shown by `cell` of the grid (cell → GOP: cell·stride, clamped to
 *  the last GOP — the final cell always shows the last GOP's keyframe). */
function gopForCell(grid: ThumbnailGrid, cell: number): number {
  const stride = grid.gopStride ?? 1;
  const c = Math.max(0, Math.min(grid.thumbCount - 1, Math.floor(cell)));
  const lastGop = _gopLayout ? _gopLayout.gopCount - 1 : Number.MAX_SAFE_INTEGER;
  return Math.min(c * stride, lastGop);
}

/** Position a strip overlay (hover / selection) over the cell of `gop`.
 *  Shared by the strip's click/hover handling and the highlight sync. */
function positionCellOverlay(
  el: HTMLElement,
  grid: ThumbnailGrid,
  gop: number,
  visible: boolean,
): void {
  const g = cellForGop(grid, gop);
  const col = g % grid.cols;
  const row = Math.floor(g / grid.cols);
  el.style.display = visible ? "block" : "none";
  el.style.width = `calc(100% / ${grid.cols})`;
  el.style.height = `calc(100% / ${grid.rows})`;
  el.style.left = `calc(${col} * 100% / ${grid.cols})`;
  el.style.top = `calc(${row} * 100% / ${grid.rows})`;
}

/** Reveal the strip area with a spinner: a queued regeneration is rendering
 *  the sheet server-side, so there is nothing to show in its place yet. */
function showThumbgridSpinner(): void {
  const host = document.getElementById("studio-thumb-grid");
  if (!host) return;
  host.style.display = "block";
  // Idempotent: the poll calls this on every attempt.
  if (host.querySelector(".studio-thumb-grid-loading")) return;
  host.innerHTML = `
    <div class="studio-thumb-grid-loading" role="status" aria-live="polite">
      <span class="studio-thumb-grid-spinner" aria-hidden="true"></span>
      Rendering thumbgrid…
    </div>
    <span class="studio-thumb-grid-hint">This usually takes a few seconds</span>
  `;
}

/** The grid URL, with the pending cache-buster when one is set. */
function thumbgridUrlForLoad(): string | null {
  const url = deriveThumbgridUrl();
  if (!url || !_thumbGridBust) return url;
  return `${url}${url.includes("?") ? "&" : "?"}v=${_thumbGridBust}`;
}

/** Re-read the grid until the regenerated sheet appears, then let the normal
 *  strip take over. Stops as soon as it is superseded (a second request, a
 *  view teardown) and gives up — with the retry button back — rather than
 *  spinning forever if the render never lands. */
async function pollForRegeneratedGrid(token: number): Promise<void> {
  for (const delay of THUMBGRID_POLL_DELAYS_MS) {
    await new Promise((resolve) => setTimeout(resolve, delay));
    if (token !== _thumbGridPollToken || !_thumbGridPending) return;
    await setupThumbgridStrip();
    // setupThumbgridStrip clears the flag when it paints a grid.
    if (token !== _thumbGridPollToken || !_thumbGridPending) return;
  }

  // Still queued after ~90 s: say so instead of leaving a spinner behind.
  _thumbGridPending = false;
  const host = document.getElementById("studio-thumb-grid");
  if (host) {
    host.innerHTML = "";
    host.style.display = "none";
  }
  const regenBtn = document.getElementById("studio-thumb-regen-btn") as HTMLButtonElement | null;
  if (regenBtn) {
    regenBtn.style.display = "inline-flex";
    regenBtn.disabled = false;
  }
  const statusEl = document.getElementById("studio-save-status");
  if (statusEl) {
    statusEl.textContent = "⏳ Still rendering on the server — reload to pick up the new grid";
    statusEl.className = "studio-save-status";
  }
}

/** Build the clickable thumbgrid strip (one cell per GOP, exactly the
 *  image the browse cards clip). Hidden entirely when the grid is missing. */
async function setupThumbgridStrip(): Promise<void> {
  const host = document.getElementById("studio-thumb-grid");
  if (!host || !_gopLayout) return;
  const url = thumbgridUrlForLoad();
  if (!url) {
    // No grid URL derivable (no sidecar thumbnail, non-.zmbc url) — the
    // grid is definitively absent, so drop the "Loading…" placeholder.
    _thumbGridLoaded = true;
    showPreviewGop(state.previewGop);
    return;
  }

  const grid = await loadServerThumbgrid(url, {
    gopCount: _gopLayout.gopCount,
    frameCount: state.decoder?.frameCount,
  });
  // Probe complete — either we have a usable grid or the file is absent.
  _thumbGridLoaded = true;
  if (!grid || grid.thumbCount < 1) {
    // While a regeneration is queued the sheet legitimately does not exist
    // yet: keep the spinner (every attempt is cache-busted, so an old sheet
    // never passes for the new one) instead of declaring the grid absent.
    if (_thumbGridPending) {
      showThumbgridSpinner();
      return;
    }
    // Absent grid: re-render so the preview swaps "Loading…" → "No
    // thumbgrid available".
    showPreviewGop(state.previewGop);
    // Show regenerate button
    const regenBtn = document.getElementById("studio-thumb-regen-btn");
    if (regenBtn) regenBtn.style.display = "inline-flex";
    return;
  }
  _thumbGrid = grid;
  // A regenerated grid has arrived: drop the pending state (and the
  // cache-buster, so later loads read the sheet the normal way) and say so.
  if (_thumbGridPending) {
    _thumbGridPending = false;
    _thumbGridBust = 0;
    const statusEl = document.getElementById("studio-save-status");
    if (statusEl) {
      statusEl.textContent = "✅ Thumbgrid regenerated";
      statusEl.className = "studio-save-status success";
    }
  }

  // The grid just became available — re-render the current GOP's cell so
  // the preview shows the real image instead of the "Loading…" placeholder.
  showPreviewGop(state.previewGop);

  host.style.display = "block";
  host.innerHTML = `
    <!-- Compact scroll strip: the grid is many rows tall (one per GOP), so
         the wrap lives inside a max-height scroll container and the
         selection outline auto-scrolls into view. Clicks/hover map with
         clientX/clientY against the wrap's rect, which is unaffected by the
         container's scroll position. -->
    <div class="studio-thumb-grid-scroll" id="studio-thumb-grid-scroll">
      <div class="studio-thumb-grid-wrap" id="studio-thumb-grid-wrap">
        <img class="studio-thumb-grid-img" src="${encodeURI(url)}" alt="" loading="lazy" />
        <div class="studio-thumb-grid-hover" id="studio-thumb-grid-hover"></div>
        <div class="studio-thumb-grid-sel" id="studio-thumb-grid-sel"></div>
      </div>
    </div>
    <span class="studio-thumb-grid-hint">Click a cell to pick its GOP · scroll for more</span>
  `;

  const wrap = host.querySelector(".studio-thumb-grid-wrap") as HTMLElement;
  const hover = host.querySelector(".studio-thumb-grid-hover") as HTMLElement;
  const sel = host.querySelector(".studio-thumb-grid-sel") as HTMLElement;

  // Reserve the grid's aspect ratio up front so the strip has height (and
  // click targets work) before the lazy <img> loads.
  wrap.style.aspectRatio = `${grid.cols * grid.cellW} / ${grid.rows * grid.cellH}`;

  const gopFromEvent = (e: MouseEvent): number => {
    const rect = wrap.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return 0;
    const col = Math.floor(((e.clientX - rect.left) / rect.width) * grid.cols);
    const row = Math.floor(((e.clientY - rect.top) / rect.height) * grid.rows);
    const cell = Math.max(0, Math.min(grid.thumbCount - 1, row * grid.cols + col));
    // The clicked cell shows a SAMPLED GOP (cell k → GOP k·stride) — the
    // preview shows exactly the image the cell displays.
    return gopForCell(grid, cell);
  };

  wrap.addEventListener("mousemove", (e) => {
    positionCellOverlay(hover, grid, gopFromEvent(e), true);
  });
  wrap.addEventListener("mouseleave", () => {
    hover.style.display = "none";
  });
  wrap.addEventListener("click", (e) => {
    const gop = gopFromEvent(e);
    selectThumbnailGop(gop);
    showPreviewGop(gop);
    revealStripSelection(host);
  });

  // Initial selection highlight (defaults to the restored GOP), revealed
  // inside the scroll container.
  positionCellOverlay(sel, grid, state.selectedThumbnailGop ?? state.previewGop, true);
  revealStripSelection(host);
  
  // Hide regen button since we have a grid
  const regenBtn = document.getElementById("studio-thumb-regen-btn");
  if (regenBtn) regenBtn.style.display = "none";
}

/** Scroll the compact strip's scroll container so the selection outline is
 *  visible (minimal motion — `nearest` only scrolls when out of view). */
function revealStripSelection(host: HTMLElement): void {
  host
    .querySelector(".studio-thumb-grid-sel")
    ?.scrollIntoView({ block: "nearest" });
}

/** Move the grid-strip selection highlight to a GOP (no-op without a strip).
 *  Also keeps the outline visible inside the compact scroll strip.
 *
 *  On stride-sampled grids (gopStride > 1) the highlight lands on the
 *  cell representing the GOP's bucket (e.g. GOP 3 → the cell showing GOP
 *  2's keyframe), matching the player's containing-cell semantics — the
 *  cell's image may differ from the preview cell for non-sampled GOPs. */
function updateGridStripHighlight(gop: number): void {
  const host = document.getElementById("studio-thumb-grid");
  if (!host) return;
  const sel = host.querySelector(".studio-thumb-grid-sel") as HTMLElement | null;
  const grid = _thumbGrid;
  if (!sel || !grid || grid.thumbCount < 1) return;
  positionCellOverlay(sel, grid, gop, true);
  revealStripSelection(host);
}

// ── Pouët apply (studio-specific) ─────────────────────────────────────

function applyPouetCandidate(candidate: PouetCandidate): void {
  const m = candidate.meta;
  readForm();  // Save any manual edits first

  const meta = state.meta || { title: "" };
  meta.title = m.title || meta.title;
  meta.type = m.type || meta.type;
  // A production can be credited to several groups — keep all of them.
  meta.groups = m.groups && m.groups.length > 0 ? m.groups : meta.groups;
  meta.group = meta.groups?.[0] || m.author || meta.group;
  // A production can run on multiple platforms — keep all of them.
  meta.platforms = m.platforms && m.platforms.length > 0 ? m.platforms : meta.platforms;
  meta.platform = meta.platforms?.[0] || meta.platform;
  meta.releaseDate = m.release_date || meta.releaseDate;
  meta.releaseParty = m.release_party || meta.releaseParty;
  meta.compo = m.compo || meta.compo;
  if (m.rank_status) {
    // pouët reports a non-numeric compo result (disqualified / n/a / not
    // shown — codes 97/98/99): carry the status and drop any numeric rank.
    meta.rankStatus = m.rank_status;
    meta.ranked = undefined;
  } else {
    meta.ranked = m.ranked ?? meta.ranked;
  }
  meta.popularity = m.popularity ?? meta.popularity;
  meta.pouet_id = m.pouet_id;

  state.meta = meta;
  populateForm();

  // Scroll to form
  document.getElementById("meta-title")?.scrollIntoView({ behavior: "smooth" });
  document.getElementById("meta-title")?.focus();
}

// ── Save ────────────────────────────────────────────────────────────────

function buildMetaPayload(): VideoMeta {
  readForm();
  const m = state.meta || { title: "" };

  // Merge with original header-derived fields (preserve read-only values from original)
  const payload: VideoMeta = { ...m };
  // `description` was dropped from the schema — it only duplicated `type`.
  // Strip any legacy value carried over from an old sidecar.
  delete payload.description;

  // Carry over technical read-only fields from original sidecar
  if (state.originalMeta) {
    for (const key of ["url", "width", "height", "frameCount", "framerateNum", "framerateDen",
      "pixelFormat", "compression", "audioCodec", "fileSize", "tags"]) {
      if (state.originalMeta[key] !== undefined) {
        (payload as any)[key] = state.originalMeta[key];
      }
    }
  }

  // Set the thumbnail GOP (thumbgrid cell). `thumbnail_keyframe` stays in
  // sync with the GOP's keyframe for older consumers (browse cards decode
  // the frame, and the card's default cell can be derived from either).
  if (state.selectedThumbnailGop !== null) {
    payload.thumbnail_gop = state.selectedThumbnailGop;
    payload.thumbnail_keyframe = gopStartFrame(state.selectedThumbnailGop);
  }

  // Studio install attribution: stamp the configured editor (SceneID user
  // from the build-time ZMBC_STUDIO_EDITOR config) on every saved sidecar,
  // so who edited the metadata is recorded. Unset on other deployments.
  const editor = configuredStudioEditor();
  if (editor) {
    payload.edited_by = {
      provider: "sceneid",
      id: editor.id,
      name: editor.name,
      username: editor.username,
    };
    // Ownership attribution: the configured editor is the video's uploader
    // (the identity "private" visibility gates on). Preserved on later
    // edits — an existing uploader is never overwritten, so re-saves don't
    // churn the field and a different editor can't silently take over.
    if (!payload.uploader) {
      payload.uploader = editor.name || editor.username;
    }
  }

  return payload;
}

/** Ask the catalog poller to redraw this video's grid and poster at the saved
 *  selection. Best-effort: the metadata is already stored, so a refusal or a
 *  network slip only leaves the browse poster until the next pass.
 */
async function queueThumbgridRerender(): Promise<void> {
  try {
    const api = apiBase();
    if (!api) return;
    const resp = await apiFetch(`${api}/api/admin/thumbgrid/regenerate`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ key: objectKeyFromUrl(state.url) }),
      signal: AbortSignal.timeout(30000),
    });
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    const statusEl = document.getElementById("studio-save-status");
    if (statusEl) {
      statusEl.textContent = "✅ Metadata saved to catalog · browse thumbnail re-rendering";
      statusEl.className = "studio-save-status success";
    }
  } catch {
    // Best-effort: never turn a successful save into an error message.
  }
}

async function saveMeta(): Promise<void> {
  if (state.saving) return;
  state.saving = true;
  state.saved = false;

  const btn = document.getElementById("studio-save-btn") as HTMLButtonElement;
  const statusEl = document.getElementById("studio-save-status")!;
  if (btn) btn.disabled = true;
  statusEl.textContent = "Building metadata…";
  statusEl.className = "studio-save-status";

  // The GOP that was saved before this edit: the browse card's poster is
  // rendered for it, so a different pick needs a re-render (see below).
  const previousGop = state.originalMeta?.thumbnail_gop;

  try {
    const payload = buildMetaPayload();
    
    // Get the object key from the URL
    const fullKey = objectKeyFromUrl(state.url);
    
    const api = apiBase();
    if (!api) {
      throw new Error("Worker API not configured (ZMBC_API_BASE_URL)");
    }
    
    statusEl.textContent = "Saving metadata to catalog…";
    
    // Prepare the update payload for Worker API
    const updatePayload: Record<string, unknown> = {};
    if (payload.title !== undefined) updatePayload.title = payload.title;
    if (payload.description !== undefined) updatePayload.description = payload.description;
    if (payload.tags !== undefined) updatePayload.tags = payload.tags;
    if (payload.group !== undefined) updatePayload.group = payload.group;
    if (payload.groups !== undefined) updatePayload.groups = payload.groups;
    if (payload.platform !== undefined) updatePayload.platform = payload.platform;
    if (payload.platforms !== undefined) updatePayload.platforms = payload.platforms;
    if (payload.type !== undefined) updatePayload.type_ = payload.type; // Worker expects type_
    if (payload.releaseDate !== undefined) updatePayload.release_date = payload.releaseDate;
    if (payload.releaseParty !== undefined) updatePayload.release_party = payload.releaseParty;
    if (payload.compo !== undefined) updatePayload.compo = payload.compo;
    if (payload.ranked !== undefined) updatePayload.ranked = payload.ranked;
    if (payload.rankStatus !== undefined) updatePayload.rank_status = payload.rankStatus;
    if (payload.popularity !== undefined) updatePayload.popularity = payload.popularity;
    if (payload.featured !== undefined) updatePayload.featured = payload.featured;
    if (payload.visibility !== undefined) updatePayload.visibility = payload.visibility;
    if (payload.uploader !== undefined) updatePayload.uploader = payload.uploader;
    if (payload.thumbnail_gop !== undefined) updatePayload.thumbnail_gop = payload.thumbnail_gop;
    if (payload.thumbnail_keyframe !== undefined) updatePayload.thumbnail_keyframe = payload.thumbnail_keyframe;
    if (payload.thumbnail !== undefined) updatePayload.thumbnail = payload.thumbnail;
    if (payload.pouet_id !== undefined) updatePayload.pouet_id = payload.pouet_id;
    
    // The session cookie authenticates; apiFetch sends it.
    const resp = await apiFetch(`${api}/api/catalog/${encodeURIComponent(fullKey)}`, {
      method: "PATCH",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(updatePayload),
      signal: AbortSignal.timeout(TIMEOUT_S3_PRESIGNED),
    });
    
    if (!resp.ok) {
      const text = await resp.text().catch(() => "");
      throw new Error(`Catalog update failed (HTTP ${resp.status}): ${text}`);
    }
    
    state.saved = true;
    // Update originalMeta so the reset button references the saved version
    state.originalMeta = JSON.parse(JSON.stringify(payload));
    statusEl.textContent = `✅ Metadata saved to catalog`;
    statusEl.className = "studio-save-status success";

    // Picking a different GOP changes the image the browse card shows at rest:
    // `<stem>.thumb.avif` is a poster rendered per thumbnail, while only the
    // hover sheet follows `thumbnail_gop`. Queue the server-side re-render so
    // the card matches what was picked, instead of keeping the old frame until
    // the video next happens to be reprocessed.
    if (typeof payload.thumbnail_gop === "number" && payload.thumbnail_gop !== previousGop) {
      void queueThumbgridRerender();
    }
    
    // "Watch now" is already visible from load; the save path re-runs this
    // after a re-save so the button tracks the (possibly new) media URL.
    updateWatchButton();
    
    // Show a temporary toast notification
    showNotification(`✅ Metadata saved to catalog`);
    
  } catch (e: any) {
    statusEl.textContent = `❌ Save failed: ${e.message}`;
    statusEl.className = "studio-save-status error";
  } finally {
    state.saving = false;
    if (btn) btn.disabled = false;
  }
}

/** Trigger server-side thumbgrid regeneration for the current video. */
async function regenerateThumbgrid(): Promise<void> {
  const btn = document.getElementById("studio-thumb-regen-btn") as HTMLButtonElement;
  const statusEl = document.getElementById("studio-save-status");
  if (statusEl) {
    statusEl.textContent = "Requesting thumbgrid regeneration…";
    statusEl.className = "studio-save-status";
  }
  if (btn) btn.disabled = true;

  try {
    const api = apiBase();
    if (!api) throw new Error("Worker API not configured (ZMBC_API_BASE_URL)");

    // Extract object key from the .zmbc URL
    const fullKey = objectKeyFromUrl(state.url);

    // Through apiFetch, not a bare fetch: the session is an HttpOnly cookie,
    // and a plain fetch defaults to same-origin credentials — so a deployment
    // whose API lives on another origin dropped the cookie and the Worker
    // answered "admin required" to a signed-in administrator.
    const resp = await apiFetch(`${api}/api/admin/thumbgrid/regenerate`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ key: fullKey }),
      signal: AbortSignal.timeout(30000),
    });

    if (resp.status === 403) {
      // The Worker allows the video's owner (or an admin). A refusal means this
      // session is neither — say so plainly instead of showing the raw JSON.
      throw new Error("not authorized for this video — sign in as its uploader or an administrator");
    }
    if (!resp.ok) {
      const text = await resp.text().catch(() => "");
      throw new Error(`Regeneration failed (HTTP ${resp.status}): ${text}`);
    }

    const data = await resp.json().catch(() => ({}));
    if (statusEl) {
      statusEl.textContent = data.message || "✅ Thumbgrid regeneration requested";
      statusEl.className = "studio-save-status success";
    }
    // Hide the button since regeneration was requested, and put the strip into
    // its pending state: the spinner stays until the sheet actually appears,
    // because the sync side renders a queued grid within seconds — not
    // instantly — and a single early reload used to repaint the old (or
    // missing) grid as if it had worked.
    if (btn) btn.style.display = "none";
    _thumbGridPending = true;
    _thumbGridBust = Date.now();
    const token = ++_thumbGridPollToken;
    showThumbgridSpinner();
    void pollForRegeneratedGrid(token);
  } catch (e: any) {
    if (statusEl) {
      statusEl.textContent = `❌ Regeneration failed: ${e.message}`;
      statusEl.className = "studio-save-status error";
    }
    if (btn) btn.disabled = false;
  }
}

// ── Event binding ──────────────────────────────────────────────────────

/** Show the "Watch now" button once a media URL is available to watch. */
function updateWatchButton(): void {
  const watchBtn = document.getElementById("studio-watch-btn") as HTMLButtonElement | null;
  if (!watchBtn || !state.url) return;
  watchBtn.style.display = "inline-flex";
}

function bindEvents(): void {
  // ── Live preview controls ──────────────────────────────────────────
  const prevBtn = document.getElementById("studio-thumb-prev") as HTMLButtonElement;
  const nextBtn = document.getElementById("studio-thumb-next") as HTMLButtonElement;
  const selectBtn = document.getElementById("studio-thumb-select-btn") as HTMLButtonElement;

  if (prevBtn) {
    prevBtn.addEventListener("click", () => {
      const prev = Math.max(0, state.previewGop - 1);
      if (prev !== state.previewGop) showPreviewGop(prev);
    });
  }

  if (nextBtn) {
    nextBtn.addEventListener("click", () => {
      const next = Math.min((_gopLayout?.gopCount ?? 1) - 1, state.previewGop + 1);
      if (next !== state.previewGop) showPreviewGop(next);
    });
  }

  if (selectBtn) {
    selectBtn.addEventListener("click", () => {
      const gop = state.previewGop;
      selectThumbnailGop(gop);
      // Update status to confirm selection.
      const statusEl = document.getElementById("studio-save-status");
      if (statusEl) {
        statusEl.textContent = `🖼️ Thumbnail set to GOP ${gop}`;
        statusEl.className = "studio-save-status success";
      }
    });
  }

  // Regenerate thumbgrid button (only visible when missing)
  const regenBtn = document.getElementById("studio-thumb-regen-btn");
  if (regenBtn) {
    regenBtn.addEventListener("click", regenerateThumbgrid);
  }

  // Save button
  const saveBtn = document.getElementById("studio-save-btn") as HTMLButtonElement;
  saveBtn.addEventListener("click", saveMeta);

  // "Watch now" button — jump to the watch page for the current media URL.
  const watchBtn = document.getElementById("studio-watch-btn") as HTMLButtonElement | null;
  watchBtn?.addEventListener("click", () => {
    if (state.url) navigate(`/watch?url=${encodeURIComponent(state.url)}`);
  });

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

  // Keep the visibility hint line in sync with the dropdown selection.
  const visSelect = document.getElementById("meta-visibility");
  visSelect?.addEventListener("change", () => {
    updateVisibilityHint((visSelect as HTMLSelectElement).value);
  });

  // Typing a numeric rank clears the pouët result-status hint — a manual
  // rank supersedes the status (see readForm).
  const rankInput = document.getElementById("meta-ranked") as HTMLInputElement | null;
  rankInput?.addEventListener("input", () => {
    if (rankInput.value) {
      const hint = document.getElementById("rank-status-hint");
      if (hint) hint.hidden = true;
    }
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
  // Drop the derived GOP layout / thumbgrid so a re-render cannot see a
  // stale strip highlight or stale preview crop.
  _gopLayout = null;
  _thumbGrid = null;
  _thumbGridLoaded = false;
  // Stop any regeneration poll: its token no longer matches, so a sleeping
  // loop exits instead of touching detached DOM.
  _thumbGridPending = false;
  _thumbGridBust = 0;
  _thumbGridPollToken++;
  _renditionFrameCount = 0;
  _renditionGopCount = 0;
  // Cancel the deferred auto-search (it may be pending if a later init step
  // threw, and must not fire on detached DOM after teardown).
  if (_autoSearchTimer) {
    clearTimeout(_autoSearchTimer);
    _autoSearchTimer = null;
  }
  if (state.decoder) {
    try { (state.decoder as any).free?.(); } catch { /* ignore */ }
    state.decoder = null;
  }
}

// ── Toast Notification ────────────────────────────────────────────────

/** Deferred auto-search timer (see renderStudio). */
let _autoSearchTimer: ReturnType<typeof setTimeout> | null = null;

/**
 * Show a temporary toast notification that auto-fades after 3.5 seconds.
 * Multiple calls reset the timer so rapid saves don't stack toasts.
 */
let _toastTimer: ReturnType<typeof setTimeout> | null = null;

function showNotification(message: string): void {
  const toast = document.getElementById("studio-toast");
  if (!toast) return;

  // Clear any existing timer
  if (_toastTimer) {
    clearTimeout(_toastTimer);
    _toastTimer = null;
  }

  // Reset animation by removing/re-adding the element
  toast.classList.remove("toast-visible");
  toast.textContent = message;

  // Force reflow so the class removal takes effect before adding it back
  void toast.offsetWidth;

  // Show the toast
  toast.classList.add("toast-visible");

  // Auto-dismiss after 3.5s
  _toastTimer = setTimeout(() => {
    toast.classList.remove("toast-visible");
    _toastTimer = null;
  }, 3500);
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

/** Description shown under the visibility dropdown for each value. */
const VISIBILITY_HINTS: Record<string, string> = {
  public: "Shown to everyone on the browse page",
  unlisted: "Hidden from browse, accessible via direct link",
  private: "Only the uploader can see it",
};

/** Set the visibility dropdown in the form (and its hint line). */
function setVisibility(val: string): void {
  const select = document.getElementById("meta-visibility") as HTMLSelectElement | null;
  if (!select) return;
  if ([...select.options].some((o) => o.value === val)) select.value = val;
  updateVisibilityHint(val);
}

/** Read the visibility dropdown from the form. */
function getVisibility(): "public" | "private" | "unlisted" {
  const select = document.getElementById("meta-visibility") as HTMLSelectElement | null;
  const val = select?.value;
  return (val === "public" || val === "private" || val === "unlisted" ? val : "public") as
    "public" | "private" | "unlisted";
}

/** Reflect the current visibility value in the hint line below the dropdown. */
function updateVisibilityHint(val: string): void {
  const hint = document.getElementById("visibility-hint");
  if (hint) hint.textContent = VISIBILITY_HINTS[val] ?? VISIBILITY_HINTS.public;
}


