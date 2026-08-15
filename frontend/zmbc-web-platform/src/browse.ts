/**
 * Browse view — landing page that lists available captures as cards.
 *
 * Draws from `manifest.json` entries served by the CMS.
 *
 * Features: text search, category filters (platform, type, group, owner,
 * party, year), active filter chips, result count.
 */

import { navigate } from "./router";
import { loadManifest, entryPlatforms, entryGroups, entryId, type ManifestEntry } from "./manifest";
import { Decoder, ZmbcMetadata } from "zmbc-web-player-shared/decoder";
import { isStudioEnabled, isUploadEnabled } from "./features";
import { TIMEOUT_META_SIDECAR } from "zmbc-web-player-shared/timeouts";
import { traceFetch } from "zmbc-web-player-shared/fetch-trace";

import { escapeHtml } from "zmbc-web-player-shared/dom";
import { canvasToDataURL } from "zmbc-web-player-shared/image-format";
import { pixelFormatShortLabel } from "zmbc-web-player-shared/format-helpers";
import {
  loadServerThumbgrid,
  getGridCell,
  type ThumbnailGrid,
} from "zmbc-web-player-shared/thumbnail-grid";
import {
  getBrowsePreferences,
  saveBrowsePreferences,
  hasWatched,
} from "zmbc-web-player-shared/user-preferences";

// ── Thumbnail helpers ──────────────────────────────────────────────────

/** Maximum number of animated preview frames to decode (capped to reduce
 *  WASM heap / decode time). 8 frames at ~150 ms each = ~1.2 s loop. */
const ANIM_PREVIEW_FRAMES = 8;

/** Interval (ms) between animated preview frames. */
const ANIM_FRAME_MS = 150;

/** Decode a thumbnail from a URL (remote or blob) into a data URL on the
 *  given image element.  Returns parsed ZmbcMetadata if available.
 *
 *  Also decodes extra frames for a hover preview animation (stored on
 *  the image element's parent card as `__animFrames`). The animation
 *  plays on mouseover and stops on mouseleave. */
async function loadThumbnail(url: string, imgEl: HTMLImageElement): Promise<ZmbcMetadata | null> {
  const decoder = new Decoder();
  try {
    await decoder.initWasm();
    await decoder.loadStreaming(url);
    if (decoder.frameCount === 0) return null;

    const header = decoder.getHeader();
    if (!header) return null;

    let meta: ZmbcMetadata | null = null;
    const metaJson = decoder.metadata_json;
    if (metaJson) {
      try {
        meta = JSON.parse(metaJson) as ZmbcMetadata;
      } catch {
        // Ignore parse errors.
      }
    }

    const frameIdx = meta?.thumbnail_keyframe ?? 0;
    const canvas = document.createElement("canvas");
    canvas.width = header.width;
    canvas.height = header.height;
    const ctx = canvas.getContext("2d")!;

    // ── Decode static frame ──
    {
      const pixels = await decoder.decodeFrame(frameIdx);
      const safe = new Uint8Array(pixels);
      const imgData = new ImageData(
        new Uint8ClampedArray(safe.buffer, safe.byteOffset, safe.byteLength),
        header.width,
        header.height,
      );
      ctx.putImageData(imgData, 0, 0);
      imgEl.src = canvasToDataURL(canvas);
      imgEl.classList.remove("placeholder");
    }

    // ── Decode extra frames for hover animation ──
    const totalFrames = Math.min(decoder.frameCount, ANIM_PREVIEW_FRAMES);
    if (totalFrames > 1) {
      const animFrames: string[] = [];

      for (let i = 0; i < totalFrames; i++) {
        const framePixels = await decoder.decodeFrame(i);
        const safeFrame = new Uint8Array(framePixels);
        const frameData = new ImageData(
          new Uint8ClampedArray(safeFrame.buffer, safeFrame.byteOffset, safeFrame.byteLength),
          header.width,
          header.height,
        );
        ctx.putImageData(frameData, 0, 0);
        animFrames.push(canvasToDataURL(canvas));
      }

      // Store frames on the card element for playback.
      const card = imgEl.closest(".card") as HTMLElement | null;
      if (card) {
        (card as any).__animFrames = animFrames;
        (card as any).__animTimer = null;

        // Mouseover: start cycling through animated frames.
        card.addEventListener("mouseenter", () => {
          const timer = (card as any).__animTimer;
          if (timer !== null) return; // Already animating.
          const frames: string[] = (card as any).__animFrames;
          if (!frames || frames.length < 2) return;

          // Skip past the static frame (index 0) so the first
          // animated frame is different from the static thumbnail.
          let idx = 1 % frames.length;

          (card as any).__animTimer = setInterval(() => {
            imgEl.src = frames[idx];
            idx = (idx + 1) % frames.length;
          }, ANIM_FRAME_MS);
        });

        // Mouseleave: restore static frame, stop cycling.
        card.addEventListener("mouseleave", () => {
          const timer = (card as any).__animTimer;
          if (timer !== null) {
            clearInterval(timer);
            (card as any).__animTimer = null;
          }
          // Restore static thumbnail.
          imgEl.src = (card as any).__animFrames[0];

        });
      }
    }

    return meta;
  } catch {
    return null;
  } finally {
    // wasm-bindgen objects aren't GC'd by JS — free the decoder's WASM
    // resources on every path (thumbnails run per card, so this would
    // otherwise leak one streaming decoder per card per render).
    decoder.free();
  }
}

// ── Thumbgrid card display ─────────────────────────────────────────────
//
// The manifest `thumbnail` points at a server-generated thumbgrid AVIF
// (a contact sheet with one cell per sampled GOP keyframe — at most 64
// cells, fixed geometry: 8 columns × N rows of 160×120 cells, no
// layout.json sidecar; the cell count derives from the source's `gopCount`
// from the manifest). Instead of showing the whole sheet squished into the
// card, we display a SINGLE cell — the configured `thumbnail_gop` (a GOP,
// mapped to its sampled cell via `gopStride`, preferred) or legacy
// `thumbnail_keyframe` (a frame, resolved to its containing cell) from the
// `.meta.json` sidecar, or the first cell — and scrub through cells with
// the horizontal mouse position (mirroring the watch scrubber).
//
// Layout parsing + frame→cell mapping live in the shared
// `zmbc-web-player-shared/thumbnail-grid` module (`loadServerThumbgrid` +
// `getGridCell`) — the same code the watch scrubber uses. Browse only adds
// per-URL memoization and the percent-based CSS positioning.

/** Cache parsed grids per thumbnail URL (manifest can list many cards). */
const _thumbgridCache = new Map<string, Promise<ThumbnailGrid | null>>();

/**
 * Fetch + size the thumbgrid for a thumbnail URL (memoized per URL).
 * Returns null when the thumbnail is not a thumbgrid (no grid file, or
 * the entry carries no `gopCount` to size the fixed 8-col geometry).
 */
async function loadThumbgrid(
  thumbUrl: string,
  entry: ManifestEntry,
): Promise<ThumbnailGrid | null> {
  let cached = _thumbgridCache.get(thumbUrl);
  if (!cached) {
    cached = loadServerThumbgrid(thumbUrl, {
      gopCount: entry.gopCount,
      frameCount: entry.frameCount,
    });
    _thumbgridCache.set(thumbUrl, cached);
  }
  return cached;
}

/** CSS `background-size` (percent) so each cell fills the element exactly. */
function thumbgridBackgroundSize(grid: ThumbnailGrid): string {
  return `${grid.cols * 100}% ${grid.rows * 100}%`;
}

/** CSS `background-position` (percent) for a given cell. */
function thumbgridCellPosition(grid: ThumbnailGrid, cell: { col: number; row: number }): string {
  const x = grid.cols > 1 ? (cell.col / (grid.cols - 1)) * 100 : 0;
  const y = grid.rows > 1 ? (cell.row / (grid.rows - 1)) * 100 : 0;
  return `${x}% ${y}%`;
}

/**
 * Upgrade a card's thumbnail element to show a single thumbgrid cell and
 * scrub cells on horizontal hover (YouTube-style, like the watch scrubber).
 * Falls back to the plain image (whole sheet) when no layout exists.
 */
async function setupThumbgridCard(
  card: HTMLElement,
  thumbEl: HTMLElement,
  thumbUrl: string,
  entry: ManifestEntry,
): Promise<void> {
  const grid = await loadThumbgrid(thumbUrl, entry);
  if (!grid || grid.thumbCount < 1) return; // keep whole-image fallback

  // Background must repeat off — the sheet is sized to a multi-cell % and
  // positioned so only one cell shows inside the element box. The URL is
  // encodeURI'd like the inline style: a raw manifest value containing `"`
  // or `)` would break the CSS url() string and kill the background.
  thumbEl.style.backgroundImage = `url("${encodeURI(thumbUrl)}")`;
  thumbEl.style.backgroundSize = thumbgridBackgroundSize(grid);
  thumbEl.style.backgroundRepeat = "no-repeat";

  // Default cell: the configured thumbnail selection (from the .meta.json
  // sidecar, best-effort) or the first cell. `thumbnail_gop` maps to the
  // stride-sampled cell that shows that GOP's keyframe (floor(gop/stride)
  // — cells beyond the sheet clamp to the last one); legacy
  // `thumbnail_keyframe` resolves via getGridCell, which clamps
  // past-the-end frames to the last cell itself.
  const sel = await loadThumbnailSelection(entry);
  let defaultCell: { col: number; row: number };
  if (sel?.gop != null) {
    const stride = grid.gopStride ?? 1;
    const g = Math.min(Math.floor(sel.gop / stride), grid.thumbCount - 1);
    defaultCell = { col: g % grid.cols, row: Math.floor(g / grid.cols) };
  } else if (sel?.frame != null) {
    defaultCell = getGridCell(grid, Math.max(0, sel.frame)) ?? { col: 0, row: 0 };
  } else {
    defaultCell = { col: 0, row: 0 };
  }

  thumbEl.style.backgroundPosition = thumbgridCellPosition(grid, defaultCell);

  // Hover: horizontal position across the card maps to a frame → cell.
  const onMove = (e: MouseEvent) => {
    if (grid.frameCount < 1) return;
    const rect = card.getBoundingClientRect();
    if (rect.width <= 0) return;
    const fraction = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
    const frame = Math.round(fraction * (grid.frameCount - 1));
    thumbEl.style.backgroundPosition = thumbgridCellPosition(grid, getGridCell(grid, frame)!);
  };
  const onLeave = () => {
    thumbEl.style.backgroundPosition = thumbgridCellPosition(grid, defaultCell);
  };
  card.addEventListener("mousemove", onMove);
  card.addEventListener("mouseleave", onLeave);
}

/** Memoize parsed `.meta.json` sidecars per URL — many cards share the same
 *  video, and concurrent cards dedupe to one fetch. Store the promise so the
 *  title upgrade and the thumbnail selection share a single request. */
const _sidecarMetaCache = new Map<string, Promise<Record<string, unknown> | null>>();

/** Best-effort fetch of the `.meta.json` sidecar for an entry (parsed as
 *  JSON). Returns null when absent/unavailable. */
async function loadSidecarMeta(
  entry: ManifestEntry,
): Promise<Record<string, unknown> | null> {
  const metaUrl = entry.url.replace(/\.zmbc(?:\?.*)?$/, ".meta.json");
  if (metaUrl === entry.url) return null;
  let cached = _sidecarMetaCache.get(metaUrl);
  if (!cached) {
    cached = (async () => {
      try {
        const resp = await fetch(metaUrl, { signal: AbortSignal.timeout(TIMEOUT_META_SIDECAR) });
        traceFetch({ kind: "meta", url: metaUrl, status: resp.status });
        if (!resp.ok) return null;
        return (await resp.json()) as Record<string, unknown>;
      } catch {
        return null;
      }
    })();
    _sidecarMetaCache.set(metaUrl, cached);
  }
  return cached;
}

/** Best-effort fetch of `.meta.json` thumbnail selection: `thumbnail_gop`
 *  (a GOP — preferred; mapped to its sampled thumbgrid cell via
 *  `gopStride`) or the legacy `thumbnail_keyframe` (a frame, resolved to
 *  its containing cell). Returns null when absent/unavailable. */
async function loadThumbnailSelection(
  entry: ManifestEntry,
): Promise<{ gop?: number; frame?: number } | null> {
  const meta = await loadSidecarMeta(entry);
  if (!meta) return null;
  const out: { gop?: number; frame?: number } = {};
  const gop = meta.thumbnail_gop;
  if (typeof gop === "number" && Number.isFinite(gop) && gop >= 0) {
    out.gop = Math.floor(gop);
  }
  const frame = meta.thumbnail_keyframe;
  if (typeof frame === "number" && Number.isFinite(frame) && frame >= 0) {
    out.frame = Math.floor(frame);
  }
  return out.gop !== undefined || out.frame !== undefined ? out : null;
}

// ── Filter state ───────────────────────────────────────────────────────

interface FilterState {
  query: string;
  platforms: string[];
  types: string[];
  groups: string[];
  owners: string[];
  parties: string[];
  years: string[];
}

let _filterState: FilterState = {
  query: "",
  platforms: [],
  types: [],
  groups: [],
  owners: [],
  parties: [],
  years: [],
};

/** Filter-state overrides carried in the browse URL (#/browse?q=…&platform=…
 *  &type=…&group=…&owner=…&party=…&year=…). Absent fields keep the saved
 *  preferences. */
export interface BrowseUrlFilters {
  query?: string;
  platforms?: string[];
  types?: string[];
  groups?: string[];
  owners?: string[];
  parties?: string[];
  years?: string[];
}

// ── Paging state ────────────────────────────────────────────────────────
//
// The browse grid renders only a window of cards at a time — the catalog
// scale stress test (docs/MEMORY.md) showed that materialising every card
// grows DOM nodes (~16/card) and decoded-thumbgrid memory linearly with the
// catalog, reaching ~16k nodes / ~1.1 GB renderer RSS at 1,000 entries.
// Filters apply across the WHOLE catalog; only the current page of matching
// entries is built as DOM, so memory stays bounded by the page size.

/** Cards rendered per page — bounds DOM nodes + decoded thumbgrids
 *  regardless of catalog size. */
export const BROWSE_PAGE_SIZE = 96;

/** All manifest entries (the full catalog, unfiltered). */
let _allEntries: ManifestEntry[] = [];
/** Entries matching the current filters (the set that gets paged). */
let _filtered: ManifestEntry[] = [];
/** Current page (1-based). */
let _page = 1;
/** One-shot page requested via the URL (#/browse?page=N), consumed by the
 *  first applyFilters pass — later filter changes reset to page 1. */
let _pendingInitialPage = 0;

/** Number of pages for the filtered set (at least 1). */
function pageCount(): number {
  return Math.max(1, Math.ceil(_filtered.length / BROWSE_PAGE_SIZE));
}

// ── Render ─────────────────────────────────────────────────────────────

/** The document-level "close dropdown on outside click" handler, tracked so
 *  `__browseCleanup` can detach it when navigating away. */
let _browseDocClickHandler: ((e: Event) => void) | null = null;

export function renderBrowse(
  container: HTMLElement,
  opts?: { page?: number; filters?: BrowseUrlFilters },
): void {
  // The page from the URL (#/browse?page=N) is applied by the first
  // applyFilters pass; filter interactions after that reset to page 1.
  _pendingInitialPage = opts?.page && opts.page >= 1 ? Math.floor(opts.page) : 0;

  // Restore saved filter preferences, falling back to defaults.
  const savedPrefs = getBrowsePreferences();
  _filterState = {
    query: savedPrefs.query ?? "",
    platforms: savedPrefs.platforms ?? [],
    types: savedPrefs.types ?? [],
    groups: savedPrefs.groups ?? [],
    owners: savedPrefs.owners ?? [],
    parties: savedPrefs.parties ?? [],
    years: savedPrefs.years ?? [],
  };

  // URL-provided filters (#/browse?q=…&platform=…&group=…&owner=…&party=…
  // &year=…) override the saved preferences — a shared link must show
  // exactly its state.
  const urlFilters = opts?.filters;
  if (urlFilters) {
    if (urlFilters.query !== undefined) _filterState.query = urlFilters.query;
    if (urlFilters.platforms !== undefined) _filterState.platforms = urlFilters.platforms;
    if (urlFilters.types !== undefined) _filterState.types = urlFilters.types;
    if (urlFilters.groups !== undefined) _filterState.groups = urlFilters.groups;
    if (urlFilters.owners !== undefined) _filterState.owners = urlFilters.owners;
    if (urlFilters.parties !== undefined) _filterState.parties = urlFilters.parties;
    if (urlFilters.years !== undefined) _filterState.years = urlFilters.years;
  }

  // Stash the cleanup function so the router can call it when
  // navigating away (prevents blob URL leaks, stops featured auto-advance,
  // and clears card hover animation timers).
  (container as any).__browseCleanup = () => {
    if (_featuredInterval) {
      clearInterval(_featuredInterval);
      _featuredInterval = null;
    }
    // Detach the document-level dropdown-close listener.
    if (_browseDocClickHandler) {
      document.removeEventListener("click", _browseDocClickHandler);
      _browseDocClickHandler = null;
    }
    // Clear any active card hover animation timers.
    const cards = container.querySelectorAll(".card");
    for (const card of cards) {
      const timer = (card as any).__animTimer;
      if (timer !== null && timer !== undefined) {
        clearInterval(timer);
      }
    }
  };

  container.innerHTML = `
    <div class="browse">
      <header class="browse-header">
        <div class="browse-header-top">
          <h1>
            <span class="logo-3d">lowres</span>
          </h1>
          <nav class="browse-nav">
            <a href="#/player" class="nav-link">▶ Player</a>
            <a href="#/encode" class="nav-link">⚡ Encode</a>
            ${isStudioEnabled() ? `<a href="#/studio" class="nav-link">✏️ Studio</a>` : ""}
            ${isUploadEnabled() ? `<a href="#/upload" class="nav-link nav-link-accent">⬆ Upload</a>` : ""}
            <a href="#/about" class="nav-link">ℹ️ About lowres</a>
          </nav>
        </div>
        <p class="tagline">Pixel-perfect demoscene captures</p>
      </header>

      <!-- ── Featured hero section ── -->
      <div class="featured-section" id="featured-section"></div>

      <!-- ── Filter bar ── -->
      <div class="filter-bar" id="filter-bar">
        <div class="filter-search">
          <span class="filter-search-icon">🔍</span>
          <input type="text" id="filter-search-input"
                 class="filter-search-input"
                 placeholder="Search demos by title, group, platform, owner…"
                 aria-label="Search demos" />
          <button id="filter-clear-search" class="filter-clear-btn" aria-label="Clear search">✕</button>
        </div>
        <div class="filter-categories" id="filter-categories">
          <div class="filter-dropdown-group">
            <label class="filter-dropdown-label">Platform</label>
            <div class="filter-dropdown" id="filter-platform">
              <button class="filter-dropdown-toggle" data-target="platform" aria-label="Filter by platform">
                All <span class="dropdown-arrow">▾</span>
              </button>
              <div class="filter-dropdown-menu" id="filter-platform-menu"></div>
            </div>
          </div>
          <div class="filter-dropdown-group">
            <label class="filter-dropdown-label">Type</label>
            <div class="filter-dropdown" id="filter-type">
              <button class="filter-dropdown-toggle" data-target="type" aria-label="Filter by type">
                All <span class="dropdown-arrow">▾</span>
              </button>
              <div class="filter-dropdown-menu" id="filter-type-menu"></div>
            </div>
          </div>
          <div class="filter-dropdown-group">
            <label class="filter-dropdown-label">Group</label>
            <div class="filter-dropdown" id="filter-group">
              <button class="filter-dropdown-toggle" data-target="group" aria-label="Filter by group">
                All <span class="dropdown-arrow">▾</span>
              </button>
              <div class="filter-dropdown-menu" id="filter-group-menu"></div>
            </div>
          </div>
          <div class="filter-dropdown-group">
            <label class="filter-dropdown-label">Owner</label>
            <div class="filter-dropdown" id="filter-owner">
              <button class="filter-dropdown-toggle" data-target="owner" aria-label="Filter by owner">
                All <span class="dropdown-arrow">▾</span>
              </button>
              <div class="filter-dropdown-menu" id="filter-owner-menu"></div>
            </div>
          </div>
          <div class="filter-dropdown-group">
            <label class="filter-dropdown-label">Party</label>
            <div class="filter-dropdown" id="filter-party">
              <button class="filter-dropdown-toggle" data-target="party" aria-label="Filter by release party">
                All <span class="dropdown-arrow">▾</span>
              </button>
              <div class="filter-dropdown-menu" id="filter-party-menu"></div>
            </div>
          </div>
          <div class="filter-dropdown-group">
            <label class="filter-dropdown-label">Year</label>
            <div class="filter-dropdown" id="filter-year">
              <button class="filter-dropdown-toggle" data-target="year" aria-label="Filter by release year">
                All <span class="dropdown-arrow">▾</span>
              </button>
              <div class="filter-dropdown-menu" id="filter-year-menu"></div>
            </div>
          </div>
        </div>
        <div class="filter-active" id="filter-active"></div>
        <div class="filter-count" id="filter-count"></div>
      </div>

      <div class="browse-grid" id="grid">
        <div class="loading">Loading…</div>
      </div>

      <!-- ── Pagination (rendered by renderPagination; hidden on a single page) ── -->
      <div class="browse-pagination" id="browse-pagination" hidden></div>
    </div>
  `;

  const grid = document.getElementById("grid")!;
  const featuredContainer = document.getElementById("featured-section");

  // The search box is a static template element — reflect the effective
  // query (URL-provided or restored from saved preferences) into it so the
  // input matches the active filter. The clear button mirrors onSearch().
  const searchEl = container.querySelector<HTMLInputElement>("#filter-search-input");
  if (searchEl) searchEl.value = _filterState.query;
  const clearSearchBtn = container.querySelector<HTMLElement>("#filter-clear-search");
  if (clearSearchBtn) clearSearchBtn.style.display = _filterState.query ? "block" : "none";

  loadManifest()
    .then((manifest) => {
      applyHeader(manifest.title, manifest.description);

      // Separate featured entries.
      const featuredEntries = manifest.entries.filter((e) => e.featured);

      if (manifest.entries.length === 0) {
        grid.innerHTML = renderEmpty();
        return;
      }

      // Render featured hero section if there are featured entries.
      if (featuredContainer && featuredEntries.length > 0) {
        renderFeaturedSection(featuredContainer, featuredEntries);
      } else if (featuredContainer) {
        featuredContainer.style.display = "none";
      }

      // Paging state: the manifest is the full catalog; only the current
      // page's matching entries are ever materialised as cards (see the
      // paging-state note above — this is what keeps DOM + decode memory
      // bounded at catalog scale).
      _allEntries = manifest.entries;
      _page = 1;

      // Filter options come from ALL manifest entries, not just the page.
      buildFilterOptions(manifest.entries);
      bindFilters(grid);
      // Computes the filtered set, renders page 1 and the pagination bar.
      applyFilters(grid);
    })
    .catch(() => {
      // The catalog manifest (and thus every card) is unreachable — take
      // over the whole view with a friendly offline page instead of a
      // cryptic inline error. Retry re-runs renderBrowse.
      renderOfflinePage(container);
    });
}

// ── Featured hero section ────────────────────────────────────────────────

let _featuredInterval: ReturnType<typeof setInterval> | null = null;

function renderFeaturedSection(
  container: HTMLElement,
  entries: ManifestEntry[],
): void {
  // Clear any previous auto-advance timer.
  if (_featuredInterval) {
    clearInterval(_featuredInterval);
    _featuredInterval = null;
  }

  container.style.display = "block";

  // Build track HTML: each featured entry is a slide.
  const slidesHtml = entries.map((entry, idx) => {
    const thumbStyle = entry.thumbnail
      ? `background-image: url("${encodeURI(entry.thumbnail)}");`
      : "";
    const badges: string[] = [];
    badges.push(...new Set(entryPlatforms(entry)));
    badges.push(...new Set(entryGroups(entry)));
    if (entry.type) badges.push(entry.type);
    const badgesHtml = badges.length
      ? `<div class="featured-badges">${badges.map((b) => `<span>${escapeHtml(b)}</span>`).join("")}</div>`
      : "";
    const ratingHtml = entry.popularity
      ? `<span class="featured-rating">★ ${entry.popularity.toFixed(1)}</span>`
      : "";
    return `<div class="featured-slide" data-id="${escapeHtml(entryId(entry))}" data-index="${idx}" role="button" tabindex="0">
      <div class="featured-slide-bg" style="${thumbStyle}"></div>
      <div class="featured-slide-overlay">
        <div class="featured-slide-content">
          ${badgesHtml}
          <h2 class="featured-slide-title">${escapeHtml(entry.title)}</h2>
          ${entry.description ? `<p class="featured-slide-desc">${escapeHtml(entry.description)}</p>` : ""}
          <div class="featured-slide-meta">
            ${ratingHtml}
            <span class="featured-meta-text">${formatMeta(entry)}</span>
          </div>
        </div>
      </div>
      ${idx === 0 ? '<div class="featured-indicator featured-indicator-active"></div>' : '<div class="featured-indicator"></div>'}
    </div>`;
  }).join("");

  // Dots navigation.
  const dotsHtml = entries.map((_, idx) =>
    `<button class="featured-dot${idx === 0 ? " active" : ""}" data-index="${idx}" aria-label="Go to slide ${idx + 1}"></button>`
  ).join("");

  container.innerHTML = `
    <div class="featured-container">
      <div class="featured-header">
        <h2 class="featured-heading">⭐ Featured</h2>
        <div class="featured-dots">${dotsHtml}</div>
      </div>
      <div class="featured-track-wrapper">
        <button class="featured-arrow featured-arrow-prev" aria-label="Previous featured">◀</button>
        <div class="featured-track" id="featured-track">
          ${slidesHtml}
        </div>
        <button class="featured-arrow featured-arrow-next" aria-label="Next featured">▶</button>
      </div>
    </div>
  `;

  // Bind navigation.
  const track = container.querySelector(".featured-track") as HTMLElement;
  const slides = track.querySelectorAll(".featured-slide");
  const dots = container.querySelectorAll(".featured-dot");
  const prevBtn = container.querySelector(".featured-arrow-prev") as HTMLButtonElement;
  const nextBtn = container.querySelector(".featured-arrow-next") as HTMLButtonElement;

  let currentIndex = 0;

  function goToSlide(index: number): void {
    if (index < 0) index = slides.length - 1;
    if (index >= slides.length) index = 0;
    currentIndex = index;
    track.style.transform = `translateX(-${currentIndex * 100}%)`;
    dots.forEach((d, i) => d.classList.toggle("active", i === currentIndex));
  }

  // Click slide to watch — routed by the stable video id.
  slides.forEach((slide) => {
    const id = (slide as HTMLElement).dataset.id;
    slide.addEventListener("click", () => {
      if (id) navigate(`/watch?id=${encodeURIComponent(id)}`);
    });
    slide.addEventListener("keydown", (e: Event) => {
      const ke = e as KeyboardEvent;
      if (ke.key === "Enter" || ke.key === " ") {
        ke.preventDefault();
        if (id) navigate(`/watch?id=${encodeURIComponent(id)}`);
      }
    });
  });

  prevBtn.addEventListener("click", () => goToSlide(currentIndex - 1));
  nextBtn.addEventListener("click", () => goToSlide(currentIndex + 1));
  dots.forEach((dot) => {
    dot.addEventListener("click", () => {
      goToSlide(parseInt((dot as HTMLElement).dataset.index || "0", 10));
    });
  });

  // Keyboard arrow navigation when track is focused.
  track.addEventListener("keydown", (e: Event) => {
    const ke = e as KeyboardEvent;
    if (ke.key === "ArrowLeft") { ke.preventDefault(); goToSlide(currentIndex - 1); }
    if (ke.key === "ArrowRight") { ke.preventDefault(); goToSlide(currentIndex + 1); }
  });

  // Auto-advance only when hovering. No autoplay on idle — the carousel
  // stays still until the user interacts with it (arrows, dots, keyboard,
  // or hovering over the track).
  container.addEventListener("mouseenter", () => {
    if (!_featuredInterval) {
      _featuredInterval = setInterval(() => goToSlide(currentIndex + 1), 6000);
    }
  });
  container.addEventListener("mouseleave", () => {
    if (_featuredInterval) {
      clearInterval(_featuredInterval);
      _featuredInterval = null;
    }
  });

  // Arrow/dot clicks are one-shot — go to slide and stay there.
  // No auto-advance resumes after manual interaction.
}

// ── Filter logic ───────────────────────────────────────────────────────

function buildFilterOptions(entries: ManifestEntry[]): void {
  const platforms = new Set<string>();
  const types = new Set<string>();
  const groups = new Set<string>();
  const owners = new Set<string>();
  const parties = new Set<string>();
  const years = new Set<string>();

  for (const e of entries) {
    for (const p of entryPlatforms(e)) platforms.add(p);
    if (e.type) types.add(e.type);
    for (const g of entryGroups(e)) groups.add(g);
    if (e.owner && e.owner.trim()) owners.add(e.owner.trim());
    if (e.releaseParty && e.releaseParty.trim()) parties.add(e.releaseParty.trim());
    const year = entryYear(e);
    if (year) years.add(year);
  }

  const sorted = (set: Set<string>) => Array.from(set).sort((a, b) => a.localeCompare(b));

  populateMenu("filter-platform-menu", sorted(platforms), "platforms");
  populateMenu("filter-type-menu", sorted(types), "types");
  populateMenu("filter-group-menu", sorted(groups), "groups");
  populateMenu("filter-owner-menu", sorted(owners), "owners");
  populateMenu("filter-party-menu", sorted(parties), "parties");
  populateMenu("filter-year-menu", sorted(years), "years");
}

/** Pull the 4-digit release year from a release-date value
 *  ("1997-03-15" → "1997"); null when absent/unparseable. The separator
 *  anchor keeps day-first strings from yielding a bogus year. */
function yearFromValue(value: unknown): string | null {
  if (typeof value !== "string" && typeof value !== "number") return null;
  const match = String(value).match(/^\s*(\d{4})(?:[-/. ]|$)/);
  return match ? match[1] : null;
}

/** Pull the 4-digit release year from an entry's release date. */
function entryYear(entry: ManifestEntry): string | null {
  return yearFromValue(entry.releaseDate);
}

function populateMenu(menuId: string, items: string[], stateKey: keyof FilterState): void {
  const menu = document.getElementById(menuId);
  if (!menu) return;

  // The menus are (re)built on every renderBrowse, AFTER URL/pref filters
  // have been folded into _filterState — reflect that effective state so a
  // link like #/browse?party=The+Gathering (or a restored preference) shows
  // its checkboxes checked instead of a misleading "All" (previously the
  // dropdown always rendered blank, so URL-driven filters looked dead).
  const active = _filterState[stateKey] as string[];

  const allLabel = document.createElement("label");
  allLabel.className = "filter-option";
  const allRadio = document.createElement("input");
  allRadio.type = "radio";
  allRadio.name = menuId;
  allRadio.value = "";
  allRadio.checked = active.length === 0;
  allRadio.className = "filter-radio";
  allRadio.addEventListener("change", () => {
    (_filterState as any)[stateKey] = [];
    _chipDirty = true;
    applyFilters(document.getElementById("grid")!);
  });
  allLabel.appendChild(allRadio);
  const allSpan = document.createElement("span");
  allSpan.textContent = "All";
  allLabel.appendChild(allSpan);
  menu.appendChild(allLabel);

  for (const item of items) {
    const label = document.createElement("label");
    label.className = "filter-option";
    label.innerHTML = `<input type="checkbox" value="${escapeHtml(item)}" class="filter-check" /> <span>${escapeHtml(item)}</span>`;
    const cb = label.querySelector(".filter-check") as HTMLInputElement;
    cb.checked = active.includes(item);
    cb.addEventListener("change", () => {
      const arr = (_filterState as any)[stateKey] as string[];
      if (cb.checked) {
        arr.push(item);
        // Uncheck "All" when a specific filter is active.
        const allRadio = menu.querySelector('input[type="radio"]') as HTMLInputElement;
        if (allRadio) allRadio.checked = false;
      } else {
        const idx = arr.indexOf(item);
        if (idx !== -1) arr.splice(idx, 1);
        // Re-check "All" if nothing selected.
        const allRadio = menu.querySelector('input[type="radio"]') as HTMLInputElement;
        if (arr.length === 0 && allRadio) allRadio.checked = true;
      }
      // Chips must re-render on every selection change — previously the
      // chip row only updated on some filter interactions, so chips never
      // appeared for checkbox selections (the chip row silently desynced
      // from the filter state). Surfaced by the OPUS-REVIEW finding-6 e2e
      // regression test.
      _chipDirty = true;
      applyFilters(document.getElementById("grid")!);
    });
    menu.appendChild(label);
  }
}

function bindFilters(grid: HTMLElement): void {
  // Search input
  const searchInput = document.getElementById("filter-search-input") as HTMLInputElement | null;
  const clearBtn = document.getElementById("filter-clear-search") as HTMLButtonElement | null;

  const onSearch = () => {
    _filterState.query = (searchInput?.value || "").toLowerCase().trim();
    if (clearBtn) {
      clearBtn.style.display = _filterState.query ? "block" : "none";
    }
    applyFilters(grid);
  };

  searchInput?.addEventListener("input", onSearch);
  clearBtn?.addEventListener("click", () => {
    if (searchInput) {
      searchInput.value = "";
      onSearch();
    }
  });

  // Dropdown toggles — close on outside click. Tracked module-level so
  // `__browseCleanup` can detach it when navigating away.
  if (_browseDocClickHandler) {
    document.removeEventListener("click", _browseDocClickHandler);
  }
  _browseDocClickHandler = (e) => {
    const target = e.target as HTMLElement;
    if (target.closest(".filter-dropdown")) return;
    document.querySelectorAll(".filter-dropdown.open").forEach((el) => el.classList.remove("open"));
  };
  document.addEventListener("click", _browseDocClickHandler);

  document.querySelectorAll(".filter-dropdown-toggle").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      const parent = (e.currentTarget as HTMLElement).closest(".filter-dropdown")!;
      parent.classList.toggle("open");
      // Close siblings
      document.querySelectorAll(".filter-dropdown.open").forEach((el) => {
        if (el !== parent) el.classList.remove("open");
      });
    });
  });

  // Keyboard navigation
  searchInput?.addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      searchInput.value = "";
      onSearch();
    }
  });
}

function applyFilters(grid: HTMLElement): void {
  // Persist current filter state to localStorage.
  saveBrowsePreferences({
    query: _filterState.query,
    platforms: _filterState.platforms,
    types: _filterState.types,
    groups: _filterState.groups,
    owners: _filterState.owners,
    parties: _filterState.parties,
    years: _filterState.years,
  });

  const query = _filterState.query.toLowerCase();
  const platforms = _filterState.platforms;
  const types = _filterState.types;
  const groups = _filterState.groups;
  const owners = _filterState.owners;
  const parties = _filterState.parties;
  const years = _filterState.years;

  // Filtering happens on the DATA (no cards built yet) — only the current
  // page of matches is materialised as DOM by renderPage().
  _filtered = _allEntries.filter((entry) => {
    const title = (entry.title || "").toLowerCase();
    const desc = ((entry as ManifestEntry).description || "").toLowerCase();
    const group = entryGroups(entry).join(" ").toLowerCase();
    const platform = entryPlatforms(entry).join(" ").toLowerCase();
    const type = ((entry as ManifestEntry).type || "").toLowerCase();
    const owner = ((entry as ManifestEntry).owner || "").toLowerCase();

    // Text search
    let visible = true;
    if (query) {
      visible =
        title.includes(query) ||
        desc.includes(query) ||
        group.includes(query) ||
        platform.includes(query) ||
        type.includes(query) ||
        owner.includes(query);
    }

    // Platform filter
    if (visible && platforms.length > 0) {
      visible = platforms.some((p) =>
        entryPlatforms(entry).some((ep) => ep.toLowerCase() === p.toLowerCase()),
      );
    }

    // Type filter
    if (visible && types.length > 0) {
      visible = types.some((t) => type === t.toLowerCase());
    }

    // Group filter — any of the entry's credited groups can match.
    if (visible && groups.length > 0) {
      visible = groups.some((g) =>
        entryGroups(entry).some((eg) => eg.toLowerCase() === g.toLowerCase()),
      );
    }

    // Owner filter — the uploader/owner display name.
    if (visible && owners.length > 0) {
      visible = owners.some((o) => o.toLowerCase() === owner);
    }

    // Party filter — the release party the production first showed at.
    if (visible && parties.length > 0) {
      const party = (entry.releaseParty || "").trim().toLowerCase();
      visible = party !== "" && parties.some((p) => p.toLowerCase() === party);
    }

    // Year filter — the 4-digit release year of the production.
    if (visible && years.length > 0) {
      const year = entryYear(entry);
      visible = year !== null && years.includes(year);
    }

    // Visibility — the browse page lists public entries only (entries
    // without a visibility field default to public).
    if (visible) {
      const entryVis = (entry as any).visibility;
      visible = (entryVis || "public") === "public";
    }

    return visible;
  });

  // A filter change always jumps back to the first page — unless this is
  // the initial render carrying the page requested in the URL.
  const requested = _pendingInitialPage;
  _pendingInitialPage = 0;
  _page = requested
    ? Math.max(1, Math.min(requested, pageCount()))
    : 1;
  renderPage(grid);

  // Update count badge + active filter chips.
  updateCount(_allEntries.length, _filtered.length);
  updateActiveChips();

  // Keep the URL in sync (replaceState — no history entry per keystroke).
  syncBrowseUrl(false);
}

// ── Page rendering ─────────────────────────────────────────────────────

/** Materialise the current page of the filtered set as cards, and refresh
 *  the pagination bar. Only BROWSE_PAGE_SIZE cards are ever in the DOM. */
function renderPage(grid: HTMLElement): void {
  const start = (_page - 1) * BROWSE_PAGE_SIZE;
  const slice = _filtered.slice(start, start + BROWSE_PAGE_SIZE);

  grid.innerHTML = "";
  for (const entry of slice) {
    grid.appendChild(makeManifestCard(entry));
  }

  renderPagination(grid);
}

/** Serialize the effective filter state + page into browse URL parameters
 *  (#/browse?page=N&q=…&platform=…&type=…&group=…&owner=…). */
function browseParams(): URLSearchParams {
  const p = new URLSearchParams();
  p.set("page", String(_page));
  if (_filterState.query) p.set("q", _filterState.query);
  for (const platform of _filterState.platforms) p.append("platform", platform);
  for (const type of _filterState.types) p.append("type", type);
  for (const group of _filterState.groups) p.append("group", group);
  for (const owner of _filterState.owners) p.append("owner", owner);
  for (const party of _filterState.parties) p.append("party", party);
  for (const year of _filterState.years) p.append("year", year);
  return p;
}

/** Keep the hash URL in sync with the effective filter state + page. Filter
 *  changes use replaceState (no history entry per keystroke); page
 *  navigation uses pushState so each page is a back/forward entry. */
function syncBrowseUrl(push: boolean): void {
  const hash = `#/browse?${browseParams().toString()}`;
  if (window.location.hash === hash) return;
  try {
    if (push) window.history.pushState(null, "", hash);
    else window.history.replaceState(null, "", hash);
  } catch {
    // Restricted contexts (jsdom quirks): URL sync is best-effort.
  }
}

/** Navigate to a page (clamped), re-render, push the URL and scroll the
 *  grid into view. Filters never call this — they reset to page 1 via
 *  applyFilters(). The URL push uses history.pushState so no hashchange
 *  fires here (no re-render); back/forward later re-emits through the
 *  router with the page from the URL. */
function goToPage(page: number, grid: HTMLElement): void {
  const next = Math.max(1, Math.min(page, pageCount()));
  if (next === _page) return;
  _page = next;
  renderPage(grid);
  syncBrowseUrl(true);
  try {
    grid.scrollIntoView({ block: "start" });
  } catch {
    // scrollIntoView is a no-op in jsdom; ignore.
  }
}

/** Rebuild the pagination bar (hidden when everything fits on one page). */
function renderPagination(grid: HTMLElement): void {
  const el = document.getElementById("browse-pagination");
  if (!el) return;

  const pages = pageCount();
  if (pages <= 1) {
    el.hidden = true;
    el.innerHTML = "";
    return;
  }
  el.hidden = false;

  const start = (_page - 1) * BROWSE_PAGE_SIZE + 1;
  const end = Math.min(_page * BROWSE_PAGE_SIZE, _filtered.length);

  el.innerHTML = `
    <button class="page-btn" data-page="prev" ${_page === 1 ? "disabled" : ""} aria-label="Previous page">← Prev</button>
    <div class="page-numbers">${pageNumberButtons(pages)}</div>
    <span class="page-range">${start}–${end} of ${_filtered.length}</span>
    <button class="page-btn" data-page="next" ${_page === pages ? "disabled" : ""} aria-label="Next page">Next →</button>
  `;

  el.querySelectorAll<HTMLElement>("[data-page]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const target = btn.dataset.page!;
      if (target === "prev") goToPage(_page - 1, grid);
      else if (target === "next") goToPage(_page + 1, grid);
      else goToPage(parseInt(target, 10), grid);
    });
  });
}

/** Page number buttons with ellipses for large page counts. */
function pageNumberButtons(pages: number): string {
  const items: (number | "…")[] = [];
  if (pages <= 7) {
    for (let i = 1; i <= pages; i++) items.push(i);
  } else {
    items.push(1);
    if (_page > 3) items.push("…");
    const lo = Math.max(2, _page - 1);
    const hi = Math.min(pages - 1, _page + 1);
    for (let i = lo; i <= hi; i++) items.push(i);
    if (_page < pages - 2) items.push("…");
    items.push(pages);
  }
  return items
    .map((i) =>
      i === "…"
        ? `<span class="page-ellipsis">…</span>`
        : `<button class="page-num${i === _page ? " active" : ""}" data-page="${i}">${i}</button>`,
    )
    .join("");
}

function updateCount(total: number, match: number): void {
  const el = document.getElementById("filter-count");
  if (!el) return;
  if (match === total) {
    el.textContent = `${total} demo${total !== 1 ? "s" : ""}`;
    el.className = "filter-count";
  } else {
    el.textContent = `${match} / ${total} demo${total !== 1 ? "s" : ""}`;
    el.className = "filter-count filter-count-active";
  }
}

// ── Active filter chips ────────────────────────────────────────────────

let _chipDirty = true;

/** Map a chip's singular category (the menu id suffix, e.g. "platform") to
 *  its plural `_filterState` key. Most are `${category}s`, but "party" is
 *  "parties" — derive it here instead of string-concatenating. */
const CHIP_STATE_KEY: Record<string, keyof FilterState> = {
  platform: "platforms",
  type: "types",
  group: "groups",
  owner: "owners",
  party: "parties",
  year: "years",
};

function updateActiveChips(): void {
  if (!_chipDirty) return;
  requestAnimationFrame(() => {
    _chipDirty = false;
    renderChips();
  });
}

function renderChips(): void {
  const el = document.getElementById("filter-active");
  if (!el) return;

  const chips: { label: string; category: string; value: string }[] = [];

  for (const p of _filterState.platforms) chips.push({ label: p, category: "platform", value: p });
  for (const t of _filterState.types) chips.push({ label: t, category: "type", value: t });
  for (const g of _filterState.groups) chips.push({ label: g, category: "group", value: g });
  for (const o of _filterState.owners) chips.push({ label: o, category: "owner", value: o });
  for (const party of _filterState.parties) chips.push({ label: party, category: "party", value: party });
  for (const year of _filterState.years) chips.push({ label: year, category: "year", value: year });

  if (chips.length === 0) {
    el.innerHTML = "";
    el.style.display = "none";
    return;
  }

  el.style.display = "flex";
  el.innerHTML = chips.map((chip) =>
    `<span class="filter-chip" data-category="${escapeHtml(chip.category)}" data-value="${escapeHtml(chip.value)}">
      ${escapeHtml(chip.label)}
      <button class="filter-chip-remove" aria-label="Remove ${escapeHtml(chip.label)} filter">✕</button>
    </span>`
  ).join("");

  // Bind remove buttons
  el.querySelectorAll(".filter-chip-remove").forEach((btn) => {
    btn.addEventListener("click", () => {
      const chip = (btn as HTMLElement).closest(".filter-chip") as HTMLElement;
      const category = chip.dataset.category as keyof FilterState;
      const value = chip.dataset.value || "";

      // The chip's data-category is the singular menu name ("platform");
      // _filterState is keyed by the plural ("platforms"). Mismatching
      // them made `arr` undefined here and every platform/type/group chip
      // removal threw TypeError — dead code until the _chipDirty fix made
      // those chips renderable (surfaced by the finding-6 e2e test).
      const stateKey = CHIP_STATE_KEY[category] ?? (`${category}s` as keyof FilterState);
      const arr = _filterState[stateKey] as unknown as string[];
      const idx = arr.indexOf(value);
      if (idx !== -1) arr.splice(idx, 1);

      // Uncheck the corresponding checkbox in the dropdown.
      const menuId = `filter-${category}-menu`;
      const menu = document.getElementById(menuId);
      if (menu) {
        // NOTE: the checkbox is written into innerHTML as
        // `value="${escapeHtml(item)}"`, so the live DOM attribute holds
        // the RAW value (the browser decodes entities on parse). Matching
        // it therefore needs CSS.escape — HTML-escaping here would look for
        // the encoded form and silently miss any value containing & < > " '
        // (see OPUS-REVIEW finding 6).
        const cb = menu.querySelector(`input[value="${CSS.escape(value)}"]`) as HTMLInputElement;
        if (cb) cb.checked = false;
        // If no filters left, check the "All" radio.
        const allRadio = menu.querySelector('input[type="radio"]') as HTMLInputElement;
        if (arr.length === 0 && allRadio) allRadio.checked = true;
      }

      _chipDirty = true;
      applyFilters(document.getElementById("grid")!);
    });
  });

  // "Clear all" button
  if (chips.length > 1) {
    const clearAll = document.createElement("button");
    clearAll.className = "filter-chip filter-chip-clear-all";
    clearAll.textContent = "✕ Clear all";
    clearAll.addEventListener("click", () => {
      _filterState.platforms = [];
      _filterState.types = [];
      _filterState.groups = [];
      _filterState.owners = [];
      _filterState.parties = [];
      _filterState.years = [];

      // Uncheck all checkboxes, re-check all radios.
      document.querySelectorAll(".filter-dropdown-menu").forEach((menu) => {
        menu.querySelectorAll('input[type="checkbox"]').forEach((cb) => ((cb as HTMLInputElement).checked = false));
        const allRadio = menu.querySelector('input[type="radio"]') as HTMLInputElement;
        if (allRadio) allRadio.checked = true;
      });

      _chipDirty = true;
      applyFilters(document.getElementById("grid")!);
    });
    el.appendChild(clearAll);
  }
}

// ── Card building ──────────────────────────────────────────────────────

function makeManifestCard(entry: ManifestEntry): HTMLElement {
  const card = document.createElement("div");
  card.className = "card";
  card.setAttribute("role", "button");
  card.tabIndex = 0;

  // Add a "seen" badge if the user has watched this video before.
  const seen = hasWatched(entry.url);
  if (seen) card.classList.add("seen");

  // Manifest `thumbnail` is a thumbgrid AVIF contact sheet: show a single
  // cell (configured keyframe or first) instead of the whole sheet, and
  // scrub cells on horizontal hover (see setupThumbgridCard). The layout
  // sidecar may be missing (plain image) — the div then falls back to the
  // whole image via `background-size: cover` in CSS.
  const thumbHtml = entry.thumbnail
    ? `<div class="card-thumb thumbgrid" role="img" aria-label="${escapeHtml(entry.title)}" style="background-image:url(&quot;${encodeURI(entry.thumbnail)}&quot;)"></div>`
    : `<div class="card-thumb placeholder">▶</div>`;

  card.innerHTML = cardInnerHtml(entry, thumbHtml);

  // Edit button overlay — only when the studio editor is enabled.
  if (isStudioEnabled()) {
    const editBtn = document.createElement("button");
    editBtn.className = "card-edit";
    editBtn.title = "Edit metadata";
    // setAttribute takes a raw string — HTML-escaping here would double-encode
    // (a title with & would be announced as "amp semicolon" by screen
    // readers). No escaping needed for attribute assignment (see OPUS-REVIEW
    // finding 9).
    editBtn.setAttribute("aria-label", `Edit metadata for ${entry.title}`);
    editBtn.textContent = "✏️";
    editBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      navigate(`/studio?id=${encodeURIComponent(entryId(entry))}`);
    });
    card.appendChild(editBtn);
  }

  const imgEl = card.querySelector(".card-thumb") as HTMLImageElement | null;
  if (imgEl && imgEl.classList.contains("placeholder")) {
    loadThumbnail(entry.url, imgEl).then((meta) => {
      if (meta) enhanceCardWithMetadata(card, meta, entry);
    });
  } else if (imgEl && entry.thumbnail) {
    // Fire-and-forget: upgrade to single-cell thumbgrid + hover scrub.
    setupThumbgridCard(card, imgEl, entry.thumbnail, entry);
  }

  // Real titles + catalog metadata (group / platform / type / year) live in
  // the `.meta.json` sidecar — the relay-written manifest keeps a filename-
  // derived title and no filter metadata until the sidecar merge lands.
  // Upgrade the card from the sidecar (the same source the watch page
  // prefers).
  upgradeCardMeta(card, entry);

  const open = () => navigate(`/watch?id=${encodeURIComponent(entryId(entry))}`);
  bindCardClick(card, open);
  return card;
}

/** Badge-row HTML: platform badge(s) (blue), type (gold), release year
 *  (green). Empty string when nothing applies. */
function cardBadgesHtml(
  platforms: string[],
  type: string | undefined,
  year: string | null,
): string {
  const badges: string[] = [];
  for (const p of platforms) {
    badges.push(`<span class="card-badge platform">${escapeHtml(p)}</span>`);
  }
  if (type) badges.push(`<span class="card-badge type">${escapeHtml(type)}</span>`);
  if (year) badges.push(`<span class="card-badge year">${escapeHtml(year)}</span>`);
  return badges.length ? `<div class="card-badges">${badges.join("")}</div>` : "";
}

/** "by GroupA, GroupB" attribution line for a card's credited groups. */
function groupLabel(groups: string[]): string {
  return groups.length ? `by ${groups.join(", ")}` : "";
}

function cardInnerHtml(
  entry: ManifestEntry,
  thumbHtml: string,
): string {
  const me = entry as ManifestEntry;
  const tags: string[] = me.tags || [];
  const tagsHtml = tags.length
    ? `<div class="card-tags">${tags
        .map((tag) => `<span class="tag">${escapeHtml(tag)}</span>`)
        .join("")}</div>`
    : "";

  // Metadata badges: platform(s) (blue), type (gold), release year (green).
  const badgesHtml = cardBadgesHtml(
    Array.from(new Set(entryPlatforms(me))),
    me.type,
    entryYear(me),
  );

  // Group attribution. `entryGroups` prefers the multi-value `groups`
  // array (filtered + trimmed) and falls back to the legacy `group`.
  const groups = Array.from(new Set(entryGroups(me)));
  const groupHtml = groups.length
    ? `<span class="card-group">${escapeHtml(groupLabel(groups))}</span>`
    : "";

  return `
    ${thumbHtml}
    <div class="card-body">
      ${badgesHtml}
      <h3 class="card-title">${escapeHtml(me.title)}</h3>
      ${groupHtml}
      <p class="card-desc">${escapeHtml(me.description || "")}</p>
      ${tagsHtml}
      <div class="card-meta">${formatMeta(me)}</div>
      ${me.popularity ? `<div class="card-rating">★ ${me.popularity.toFixed(1)} / 10</div>` : ""}
    </div>
  `;
}

function bindCardClick(card: HTMLElement, handler: () => void): void {
  card.addEventListener("click", handler);
  card.addEventListener("keydown", (e) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      handler();
    }
  });
}

/** Best-effort: enrich a card with the catalog metadata the relay-written
 *  manifest is missing — the real title plus group / platform / type / year
 *  from the `.meta.json` sidecar (the same source the watch page prefers).
 *  The manifest keeps a filename-derived title and no filter metadata until
 *  the sidecar merge lands, so cards and their badges are upgraded once the
 *  sidecar resolves. Fire-and-forget; the fetch is memoized per URL. */
async function upgradeCardMeta(card: HTMLElement, entry: ManifestEntry): Promise<void> {
  const meta = await loadSidecarMeta(entry);
  if (!meta) return;

  // Title.
  const real = meta.title;
  if (typeof real === "string" && real.trim()) {
    const trimmed = real.trim();
    if (trimmed !== entry.title) {
      const titleEl = card.querySelector<HTMLElement>(".card-title");
      if (titleEl) {
        titleEl.textContent = trimmed;
        titleEl.title = trimmed;
      }
    }
  }

  // Badges + group: merge sidecar platforms/type/year/groups with whatever
  // the manifest already carried (a fully-merged manifest wins on its own
  // fields — the merge never shrinks them).
  const platforms = mergeStringList(entryPlatforms(entry), meta.platforms);
  const type = entry.type?.trim() || trimmedString(meta.type);
  const year = entryYear(entry) || yearFromValue(meta.releaseDate);
  const groups = mergeStringList(entryGroups(entry), meta.groups);

  updateCardBadges(card, platforms, type, year);
  updateCardGroup(card, groups);
}

function trimmedString(v: unknown): string {
  return typeof v === "string" && v.trim() ? v.trim() : "";
}

function stringList(v: unknown): string[] {
  if (!Array.isArray(v)) return [];
  return v
    .filter((s): s is string => typeof s === "string" && s.trim().length > 0)
    .map((s) => s.trim());
}

function mergeStringList(existing: string[], incoming: unknown): string[] {
  return Array.from(new Set([...existing, ...stringList(incoming)]));
}

function updateCardBadges(
  card: HTMLElement,
  platforms: string[],
  type: string | undefined,
  year: string | null,
): void {
  const html = cardBadgesHtml(platforms, type, year);
  const existing = card.querySelector(".card-badges");
  if (existing) {
    existing.outerHTML = html;
    return;
  }
  if (!html) return;
  const titleEl = card.querySelector(".card-title");
  if (!titleEl?.parentNode) return;
  const wrap = document.createElement("div");
  wrap.innerHTML = html;
  titleEl.parentNode.insertBefore(wrap.firstElementChild!, titleEl);
}

function updateCardGroup(card: HTMLElement, groups: string[]): void {
  const label = groupLabel(groups);
  const existing = card.querySelector(".card-group");
  if (existing) {
    if (label) existing.textContent = label;
    else existing.remove();
    return;
  }
  if (!label) return;
  const titleEl = card.querySelector(".card-title");
  if (!titleEl?.parentNode) return;
  const span = document.createElement("span");
  span.className = "card-group";
  span.textContent = label;
  titleEl.parentNode.insertBefore(span, titleEl.nextSibling);
}

// ── Metadata enhancement ───────────────────────────────────────────────

function enhanceCardWithMetadata(
  card: HTMLElement,
  meta: ZmbcMetadata,
  entry: ManifestEntry,
): void {
  const body = card.querySelector(".card-body");
  if (!body) return;

  if (meta.author && !entry.title?.includes(meta.author)) {
    const authorEl = document.createElement("div");
    authorEl.className = "card-author";
    authorEl.textContent = `by ${meta.author}`;
    const title = body.querySelector(".card-title");
    if (title?.nextSibling) {
      body.insertBefore(authorEl, title.nextSibling);
    } else {
      body.appendChild(authorEl);
    }
  }

  if (meta.tags?.length && !entry.tags?.length) {
    const existingTags = body.querySelector(".card-tags");
    if (existingTags) existingTags.remove();

    const tagsDiv = document.createElement("div");
    tagsDiv.className = "card-tags";
    tagsDiv.innerHTML = meta.tags
      .map((tag) => `<span class=\"tag\">${escapeHtml(tag)}</span>`)
      .join("");
    body.appendChild(tagsDiv);
  }
}

// ── Formatting helpers ─────────────────────────────────────────────────

function formatMeta(entry: {
  width?: number; height?: number;
  frameCount?: number; framerateNum?: number; framerateDen?: number;
  pixelFormat?: number;
}): string {
  const parts: string[] = [];
  if (entry.width && entry.height) {
    parts.push(`${entry.width}×${entry.height}`);
  }
  if (entry.frameCount && entry.framerateNum && entry.framerateDen && entry.framerateNum > 0 && entry.framerateDen > 0) {
    const fps = entry.framerateNum / entry.framerateDen;
    const seconds = entry.frameCount / fps;
    parts.push(`${formatDuration(seconds)} @ ${fps.toFixed(2)} fps`);
  }
  if (entry.pixelFormat !== undefined && entry.pixelFormat !== 0) {
    parts.push(pixelFormatShortLabel(entry.pixelFormat));
  }
  return parts.join(" · ");
}

function formatDuration(seconds: number): string {
  const m = Math.floor(seconds / 60);
  const s = Math.floor(seconds % 60);
  return `${m}:${s.toString().padStart(2, "0")}`;
}

function applyHeader(title?: string, description?: string): void {
  const header = document.querySelector(".browse-header");
  if (!header) return;
  const h1 = header.querySelector("h1");
  const tagline = header.querySelector(".tagline");
  if (title && h1) h1.textContent = title;
  if (description && tagline) tagline.textContent = description;
}

function renderEmpty(): string {
  const uploadCta = isUploadEnabled()
    ? ` or <a href="#/upload">upload a <code>.zmbc</code> file</a>`
    : "";
  return `
    <div class="empty">
      <p>Your collection is empty.</p>
      <p><a href="#/encode">Encode an AVI</a>${uploadCta} to get started.</p>
    </div>
  `;
}

/**
 * Full-page "catalog offline" state — shown when the catalog manifest
 * can't be reached. Mirrors the about page's big 3D logo treatment
 * (`.about-logo-3d` + glow ring), a friendly "we will be back soon"
 * message, and a retry button that re-runs renderBrowse. The browse
 * header nav stays available so the user can still roam the app.
 */
function renderOfflinePage(container: HTMLElement): void {
  container.innerHTML = `
    <div class="offline-page">
      <header class="browse-header">
        <div class="browse-header-top">
          <h1>
            <span class="logo-3d">lowres</span>
          </h1>
          <nav class="browse-nav">
            <a href="#/player" class="nav-link">▶ Player</a>
            <a href="#/encode" class="nav-link">⚡ Encode</a>
            ${isStudioEnabled() ? `<a href="#/studio" class="nav-link">✏️ Studio</a>` : ""}
            ${isUploadEnabled() ? `<a href="#/upload" class="nav-link nav-link-accent">⬆ Upload</a>` : ""}
            <a href="#/about" class="nav-link">ℹ️ About lowres</a>
          </nav>
        </div>
      </header>

      <div class="offline-hero">
        <div class="about-logo-wrapper">
          <div class="about-logo-glow"></div>
          <span class="about-logo-3d">lowres</span>
        </div>
        <p class="offline-title">Catalog offline</p>
        <p class="offline-subtitle">
          We will be back soon — the catalog couldn't be reached.
          Please try again in a moment.
        </p>
        <button id="offline-retry" class="about-btn-primary offline-retry"
                aria-label="Retry loading the catalog">↻ Retry</button>
      </div>
    </div>
  `;

  container.querySelector("#offline-retry")?.addEventListener("click", () => {
    renderBrowse(container);
  });
}
