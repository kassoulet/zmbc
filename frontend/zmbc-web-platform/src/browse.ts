/**
 * Browse view — landing page that lists available captures as cards.
 *
 * Draws from the catalog API entries (the Worker database).
 *
 * Features: text search, category filters (platform, type, group, uploader,
 * party, year), active filter chips, result count.
 */

import { navigate, routeHref } from "./router";
import { loadManifest, entryPlatforms, entryGroups, entryId, type ManifestEntry } from "./manifest";
import { Decoder, ZmbcMetadata } from "zmbc-web-player-shared/decoder";
import { isStudioEnabled, isUploadEnabled } from "./features";

import { escapeHtml } from "zmbc-web-player-shared/dom";
import { canvasToDataURL } from "zmbc-web-player-shared/image-format";
import { pixelFormatShortLabel } from "zmbc-web-player-shared/format-helpers";
import { renderAuthButton } from "./auth";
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
// card, we display a SINGLE cell — the configured `thumbnailGop` (a GOP,
// mapped to its sampled cell via `gopStride`, preferred) or legacy
// `thumbnailKeyframe` (a frame, resolved to its containing cell) from the
// manifest entry (the catalog writer merges the sidecar), or the first cell — as
// the card's RESTING image, and scrub through cells with the horizontal
// mouse position (mirroring the watch scrubber). The card never depends on
// the server-rendered `<stem>.thumb.avif` poster for the selection: that
// poster is only the fast first paint while the sheet loads.
//
// Layout parsing + frame→cell mapping live in the shared
// `zmbc-web-player-shared/thumbnail-grid` module (`loadServerThumbgrid` +
// `getGridCell`) — the same code the watch scrubber uses. Browse only adds
// per-URL memoization and the percent-based CSS positioning.

/** Cache parsed grids per thumbnail URL (manifest can list many cards). */
const _thumbgridCache = new Map<string, Promise<ThumbnailGrid | null>>();

/**
 * Size the thumbgrid for a thumbnail URL (memoized per URL). No network:
 * the geometry derives from the manifest `gopCount` (probe: false — the
 * sheet itself loads on demand via {@link loadSheet}). Returns
 * null when the entry carries no `gopCount`.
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
      probe: false,
    });
    _thumbgridCache.set(thumbUrl, cached);
  }
  return cached;
}

// ── Sheet loading ──────────────────────────────────────────────────────
//
// A card paints its small `<stem>.thumb.avif` poster first, then the whole
// sheet (~56× the pixels) once it loads — the sheet's selected cell is the
// resting image, so it is requested for every card, not only on hover.
// One fetch per sheet URL, ever: the resting load, hover and idle prefetch
// share `_sheetCache` (the prefetch is a no-op once the card asked for it).

/** Sheet URL → resolves true once loaded AND decoded (false on error). */
const _sheetCache = new Map<string, Promise<boolean>>();

/** Load + decode a sheet once (memoized). `low` marks idle prefetches. */
export function loadSheet(url: string, low = false): Promise<boolean> {
  let p = _sheetCache.get(url);
  if (!p) {
    const img = new Image();
    img.decoding = "async";
    if (low) img.setAttribute("fetchpriority", "low");
    p = new Promise<boolean>((resolve) => {
      img.onload = () => resolve(true);
      img.onerror = () => resolve(false);
      img.src = url;
    }).then((ok) =>
      // Decode off the critical path so the first scrub frame never
      // stutters; a decode() failure on a loaded image still shows it.
      ok && typeof img.decode === "function" ? img.decode().then(() => true, () => true) : ok,
    );
    _sheetCache.set(url, p);
  }
  return p;
}

/** Idle prefetch of in-viewport sheets: ≤ 2 in flight, low priority,
 *  never on Save-Data / slow links. One instance per rendered browse view
 *  (`__browseCleanup` stops it). */
export class SheetPrefetcher {
  static readonly MAX_CONCURRENT = 2;
  private queue: string[] = [];
  private active = 0;
  private stopped = false;
  private observer: IntersectionObserver | null = null;
  private urls = new WeakMap<Element, string>();

  constructor() {
    if (!SheetPrefetcher.allowed() || typeof IntersectionObserver === "undefined") return;
    this.observer = new IntersectionObserver((entries) => {
      for (const e of entries) {
        const url = this.urls.get(e.target);
        if (!url) continue;
        if (e.isIntersecting) this.enqueue(url);
        else this.queue = this.queue.filter((u) => u !== url); // left the viewport
      }
    });
  }

  /** Save-Data or a slow effective connection disables prefetch. */
  static allowed(): boolean {
    const c = (navigator as any).connection;
    if (!c) return true;
    return !c.saveData && !["slow-2g", "2g", "3g"].includes(c.effectiveType);
  }

  /** Watch a card; its sheet is queued while it intersects the viewport. */
  observe(el: Element, url: string): void {
    if (!this.observer) return;
    this.urls.set(el, url);
    this.observer.observe(el);
  }

  stop(): void {
    this.stopped = true;
    this.queue = [];
    this.observer?.disconnect();
  }

  private enqueue(url: string): void {
    if (this.stopped || _sheetCache.has(url) || this.queue.includes(url)) return;
    this.queue.push(url);
    this.pump();
  }

  private pump(): void {
    if (this.stopped || this.active >= SheetPrefetcher.MAX_CONCURRENT || !this.queue.length) return;
    this.active++;
    idle(() => {
      const url = this.queue.shift();
      const done = () => {
        this.active--;
        this.pump();
      };
      if (this.stopped || !url) return done();
      loadSheet(url, true).then(done);
    });
  }
}

/** requestIdleCallback with a setTimeout fallback (Safari). */
function idle(fn: () => void): void {
  if (typeof requestIdleCallback === "function") requestIdleCallback(fn, { timeout: 2000 });
  else setTimeout(fn, 200);
}

/** The view's prefetcher (set by renderBrowse, stopped by its cleanup). */
let _prefetcher: SheetPrefetcher | null = null;

/** Browse-card poster URL: `<stem>.thumb.avif` beside the `.zmbc` or `.mkv`. */
function posterUrl(entry: ManifestEntry): string | null {
  return /\.(?:zmbc|mkv)$/i.test(entry.url)
    ? entry.url.replace(/\.(?:zmbc|mkv)$/i, ".thumb.avif")
    : null;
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

/** Turn a card thumb into the "▶" placeholder (poster and sheet failed). */
function showPlaceholder(thumbEl: HTMLElement): void {
  thumbEl.className = "card-thumb placeholder";
  thumbEl.textContent = "▶";
}

/**
 * Wire a card's thumbnail: the sheet's SELECTED cell is the resting image
 * (the GOP `thumbnailGop` / legacy `thumbnailKeyframe` names, else the first
 * cell), so the card always shows the thumbnail picked in the studio. The
 * small `<img>` poster paints first as a cheap placeholder and is hidden as
 * soon as the sheet is ready; the sheet is requested immediately, not just
 * on hover. Hover then scrubs cells YouTube-style (like the watch scrubber).
 * Fallback chain: poster → sheet (legacy, no poster yet) → placeholder. The
 * sheet URL goes through `style.setProperty`.
 */
async function setupThumbgridCard(
  card: HTMLElement,
  thumbEl: HTMLElement,
  thumbUrl: string,
  entry: ManifestEntry,
): Promise<void> {
  const poster = thumbEl.querySelector("img.card-poster") as HTMLImageElement | null;
  const grid = await loadThumbgrid(thumbUrl, entry);

  // Default cell: the configured thumbnail selection (from the manifest's
  // `thumbnailGop`/`thumbnailKeyframe`, best-effort) or the first cell.
  // `thumbnailGop` maps to the stride-sampled cell that shows that GOP's
  // keyframe (floor(gop/stride) — cells beyond the sheet clamp to the last
  // one); legacy `thumbnailKeyframe` resolves via getGridCell, which clamps
  // past-the-end frames to the last cell itself.
  let defaultCell = { col: 0, row: 0 };
  const sel = thumbnailSelection(entry);
  if (grid && sel?.gop != null) {
    const stride = grid.gopStride ?? 1;
    const g = Math.min(Math.floor(sel.gop / stride), grid.thumbCount - 1);
    defaultCell = { col: g % grid.cols, row: Math.floor(g / grid.cols) };
  } else if (grid && sel?.frame != null) {
    defaultCell = getGridCell(grid, Math.max(0, sel.frame)) ?? defaultCell;
  }

  // Sheet → the element background (sized to show one cell when the grid
  // geometry is known; else the CSS default cover of the whole image).
  // `sheet-ready` hides the placeholder poster once the selected cell is
  // actually painted.
  let ready = false;
  const showSheet = (): Promise<boolean> =>
    loadSheet(thumbUrl).then((ok) => {
      if (ok && !ready) {
        ready = true;
        thumbEl.style.setProperty("background-image", `url("${encodeURI(thumbUrl)}")`);
        if (grid && grid.thumbCount >= 1) {
          thumbEl.style.backgroundSize = thumbgridBackgroundSize(grid);
          thumbEl.style.backgroundRepeat = "no-repeat";
          thumbEl.style.backgroundPosition = thumbgridCellPosition(grid, defaultCell);
        }
        thumbEl.classList.add("sheet-ready");
      }
      return ok;
    });

  // The selected cell is the card's resting image, so start the sheet now —
  // waiting for pointerenter left the poster (which a studio pick only
  // refreshes after a server-side re-render) as the only thing on screen.
  const initialSheet = showSheet();

  if (poster) {
    poster.addEventListener("error", () => {
      // No poster (legacy video, not backfilled yet): the sheet is the
      // rest image; no sheet either → placeholder.
      poster.remove();
      initialSheet.then((ok) => {
        if (!ok) showPlaceholder(thumbEl);
      });
    }, { once: true });
    const src = posterUrl(entry);
    if (src) {
      poster.setAttribute("src", src);
      // Prefetch only once the poster settled: visible posters paint first.
      const settled = () => _prefetcher?.observe(card, thumbUrl);
      poster.addEventListener("load", settled, { once: true });
      poster.addEventListener("error", settled, { once: true });
    } else {
      poster.dispatchEvent(new Event("error"));
    }
  }

  // The sheet is already loading (it is the resting image); hover/focus just
  // re-enter the memoized load so a late error can still be retried.
  card.addEventListener("pointerenter", () => void showSheet());
  card.addEventListener("focus", () => void showSheet());

  if (!grid || grid.thumbCount < 1) return; // whole-image fallback: no scrub
  // Hover: horizontal position across the card maps to a frame → cell.
  const onMove = (e: MouseEvent) => {
    if (!ready || grid.frameCount < 1) return; // poster keeps showing
    const rect = card.getBoundingClientRect();
    if (rect.width <= 0) return;
    const fraction = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
    const frame = Math.round(fraction * (grid.frameCount - 1));
    thumbEl.classList.add("scrubbing");
    thumbEl.style.backgroundPosition = thumbgridCellPosition(grid, getGridCell(grid, frame)!);
  };
  const onLeave = () => {
    thumbEl.classList.remove("scrubbing");
    if (ready) thumbEl.style.backgroundPosition = thumbgridCellPosition(grid, defaultCell);
  };
  card.addEventListener("mousemove", onMove);
  card.addEventListener("mouseleave", onLeave);
}

/** Thumbgrid cell selection from the manifest entry (the catalog writer merges
 *  the `.meta.json` sidecar's `thumbnail_gop` / `thumbnail_keyframe` into
 *  the manifest as `thumbnailGop` / `thumbnailKeyframe`). Returns null when
 *  the entry carries neither. */
function thumbnailSelection(
  entry: ManifestEntry,
): { gop?: number; frame?: number } | null {
  const out: { gop?: number; frame?: number } = {};
  const gop = entry.thumbnailGop;
  if (typeof gop === "number" && Number.isFinite(gop) && gop >= 0) {
    out.gop = Math.floor(gop);
  }
  const frame = entry.thumbnailKeyframe;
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
  uploaders: string[];
  parties: string[];
  years: string[];
}

let _filterState: FilterState = {
  query: "",
  platforms: [],
  types: [],
  groups: [],
  uploaders: [],
  parties: [],
  years: [],
};

/** Filter-state overrides carried in the browse URL (#/browse?q=…&platform=…
 *  &type=…&group=…&uploader=…&party=…&year=…). Absent fields keep the saved
 *  preferences. */
export interface BrowseUrlFilters {
  query?: string;
  platforms?: string[];
  types?: string[];
  groups?: string[];
  uploaders?: string[];
  parties?: string[];
  years?: string[];
}

// ── Paging state ────────────────────────────────────────────────────────
//
// The browse grid renders only a window of cards at a time — the catalog
// scale stress test (docs/PERF.md, Memory baselines) showed that materialising every card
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
    uploaders: savedPrefs.uploaders ?? [],
    parties: savedPrefs.parties ?? [],
    years: savedPrefs.years ?? [],
  };

  // URL-provided filters (#/browse?q=…&platform=…&group=…&uploader=…&party=…
  // &year=…) override the saved preferences — a shared link must show
  // exactly its state.
  const urlFilters = opts?.filters;
  if (urlFilters) {
    if (urlFilters.query !== undefined) _filterState.query = urlFilters.query;
    if (urlFilters.platforms !== undefined) _filterState.platforms = urlFilters.platforms;
    if (urlFilters.types !== undefined) _filterState.types = urlFilters.types;
    if (urlFilters.groups !== undefined) _filterState.groups = urlFilters.groups;
    if (urlFilters.uploaders !== undefined) _filterState.uploaders = urlFilters.uploaders;
    if (urlFilters.parties !== undefined) _filterState.parties = urlFilters.parties;
    if (urlFilters.years !== undefined) _filterState.years = urlFilters.years;
  }

  // Stash the cleanup function so the router can call it when
  // navigating away (prevents blob URL leaks, stops featured auto-advance,
  // and clears card hover animation timers).
  _prefetcher?.stop();
  _prefetcher = new SheetPrefetcher();
  const prefetcher = _prefetcher;
  (container as any).__browseCleanup = () => {
    prefetcher.stop();
    if (_prefetcher === prefetcher) _prefetcher = null;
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
            <div id="browse-auth-btn"></div>
            <div id="settings-slot"></div>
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
                 placeholder="Search demos by title, group, platform, uploader…"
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
          <!-- remove when we have uploaders
          <div class="filter-dropdown-group">
            <label class="filter-dropdown-label">Uploader</label>
            <div class="filter-dropdown" id="filter-uploader">
              <button class="filter-dropdown-toggle" data-target="uploader" aria-label="Filter by uploader">
                All <span class="dropdown-arrow">▾</span>
              </button>
              <div class="filter-dropdown-menu" id="filter-uploader-menu"></div>
            </div>
          </div>
          -->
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

  // Render auth button in header nav
  const authBtnContainer = document.getElementById("browse-auth-btn");
  if (authBtnContainer) {
    renderAuthButton(authBtnContainer);
  }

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
      // The user already navigated away (router cleared the container, so
      // the grid is detached): don't clobber the view that replaced us.
      if (!grid.isConnected) return;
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
  // The thumbnail value used to be interpolated into
  // a style="${thumbStyle}" attribute — a `"` in the value closed the
  // attribute and any following text became attributes (onmouseover=…).
  // The stylesheet now consumes a CSS custom property set from JS, and the
  // value is only ever assigned via the CSSOM (el.style.setProperty), which
  // cannot break out of a declaration. Entries without a thumbnail fall back
  // to the overlay gradient.
  const slidesHtml = entries.map((entry, idx) => {
    const badges: string[] = [];
    badges.push(entryMediaKind(entry) === "av1" ? "AV1" : "ZMBC");
    badges.push(...new Set(entryPlatforms(entry)));
    badges.push(...new Set(entryGroups(entry)));
    if (entry.type) badges.push(entry.type);
    const badgesHtml = badges.length
      ? `<div class="featured-badges">${badges.map((b) => `<span>${escapeHtml(b)}</span>`).join("")}</div>`
      : "";
    const popularityText = formatPopularity(entry.popularity);
    const ratingHtml = popularityText
      ? `<span class="featured-rating">★ ${popularityText}</span>`
      : "";
const watchUrl = `/watch?v=${encodeURIComponent(entryId(entry))}`;
    return `<a class="featured-slide" href="${watchUrl}" data-id="${escapeHtml(entryId(entry))}" data-index="${idx}" tabindex="0">
      <div class="featured-slide-bg${entry.thumbnail ? " featured-slide-bg-img" : ""}"></div>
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
    </a>`;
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

  // Declared before the background loop below uses it (it used to be
  // declared after, a TDZ ReferenceError that blanked browse whenever a
  // featured entry had a thumbnail).
  const track = container.querySelector(".featured-track") as HTMLElement;

  // Assign each slide's background via the CSSOM — a style attribute
  // can be broken out of; setProperty cannot inject selectors or markup.
  entries.forEach((entry, idx) => {
    if (!entry.thumbnail) return;
    const bg = track.querySelector<HTMLElement>(`.featured-slide[data-index="${idx}"] .featured-slide-bg`);
    if (!bg) return;
    try {
      bg.style.setProperty("background-image", `url("${encodeURI(entry.thumbnail)}")`);
    } catch {
      // Unparseable URL — leave the gradient fallback in place.
    }
  });

  // Bind navigation.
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
  // Now that slides are <a> tags with href, browser handles navigation natively.
  // Keyboard activation (Enter/Space) is handled natively by <a> for links.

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
  const uploaders = new Set<string>();
  const parties = new Set<string>();
  const years = new Set<string>();

  for (const e of entries) {
    for (const p of entryPlatforms(e)) platforms.add(p);
    if (e.type) types.add(e.type);
    for (const g of entryGroups(e)) groups.add(g);
    if (e.uploader && e.uploader.trim()) uploaders.add(e.uploader.trim());
    if (e.releaseParty && e.releaseParty.trim()) parties.add(e.releaseParty.trim());
    const year = entryYear(e);
    if (year) years.add(year);
  }

  const sorted = (set: Set<string>) => Array.from(set).sort((a, b) => a.localeCompare(b));

  populateMenu("filter-platform-menu", sorted(platforms), "platforms");
  populateMenu("filter-type-menu", sorted(types), "types");
  populateMenu("filter-group-menu", sorted(groups), "groups");
  populateMenu("filter-uploader-menu", sorted(uploaders), "uploaders");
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
      // from the filter state). Surfaced by the filter-chip e2e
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
    uploaders: _filterState.uploaders,
    parties: _filterState.parties,
    years: _filterState.years,
  });

  const query = _filterState.query.toLowerCase();
  const platforms = _filterState.platforms;
  const types = _filterState.types;
  const groups = _filterState.groups;
  const uploaders = _filterState.uploaders;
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
    const uploader = ((entry as ManifestEntry).uploader || "").toLowerCase();

    // Text search
    let visible = true;
    if (query) {
      visible =
        title.includes(query) ||
        desc.includes(query) ||
        group.includes(query) ||
        platform.includes(query) ||
        type.includes(query) ||
        uploader.includes(query);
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

    // Uploader filter — the uploader display name.
    if (visible && uploaders.length > 0) {
      visible = uploaders.some((o) => o.toLowerCase() === uploader);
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
 *  (/?page=N&q=…&platform=…&type=…&group=…&uploader=…). */
function browseParams(): URLSearchParams {
  const p = new URLSearchParams();
  p.set("page", String(_page));
  if (_filterState.query) p.set("q", _filterState.query);
  for (const platform of _filterState.platforms) p.append("platform", platform);
  for (const type of _filterState.types) p.append("type", type);
  for (const group of _filterState.groups) p.append("group", group);
  for (const uploader of _filterState.uploaders) p.append("uploader", uploader);
  for (const party of _filterState.parties) p.append("party", party);
  for (const year of _filterState.years) p.append("year", year);
  return p;
}

/** Keep the clean URL in sync with the effective filter state + page. Filter
 *  changes use replaceState (no history entry per keystroke); page
 *  navigation uses pushState so each page is a back/forward entry. */
function syncBrowseUrl(push: boolean): void {
  const params = browseParams();
  // Only include page if > 1 (page 1 is implicit)
  if (_page <= 1) params.delete("page");
  // Mount-path aware: on a subpath deploy the browse grid lives at
  // `/zmbc/`, not at the domain root.
  const url = `${routeHref("/")}?${params.toString()}`;
  if (window.location.pathname + window.location.search === url) return;
  try {
    if (push) window.history.pushState(null, "", url);
    else window.history.replaceState(null, "", url);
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
  uploader: "uploaders",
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
  for (const o of _filterState.uploaders) chips.push({ label: o, category: "uploader", value: o });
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
        // the encoded form and silently miss any value containing & < > " '.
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
      _filterState.uploaders = [];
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
  const watchUrl = `/watch?v=${encodeURIComponent(entryId(entry))}`;
  const card = document.createElement("a");
  card.className = "card";
  card.href = watchUrl;
  // Accessibility: link role is implicit for <a>, but we keep tabIndex=0
  // for focus styling consistency with the previous button-like behavior.
  card.tabIndex = 0;

  // Add a "seen" badge if the user has watched this video before.
  const seen = hasWatched(entry.url);
  if (seen) card.classList.add("seen");

  // Manifest `thumbnail` is a thumbgrid AVIF contact sheet. The
  // card shows the small `<stem>.thumb.avif` poster `<img>` (src set as an
  // attribute in setupThumbgridCard — never interpolated; width/height
  // reserve the 4:3 box) and loads the sheet only to scrub on hover.
  const thumbHtml = entry.thumbnail
    ? `<div class="card-thumb thumbgrid" role="img" aria-label="${escapeHtml(entry.title)}"><img class="card-poster" alt="" width="320" height="240" loading="lazy" decoding="async"></div>`
    : `<div class="card-thumb placeholder">▶</div>`;

  card.innerHTML = cardInnerHtml(entry, thumbHtml);

  // Edit button overlay — only when the studio editor is enabled.
  if (isStudioEnabled()) {
    const editBtn = document.createElement("button");
    editBtn.className = "card-edit requires-auth";
    editBtn.title = "Edit metadata";
    // setAttribute takes a raw string — HTML-escaping here would double-encode
    // (a title with & would be announced as "amp semicolon" by screen
    // readers). No escaping needed for attribute assignment.
    editBtn.setAttribute("aria-label", `Edit metadata for ${entry.title}`);
    editBtn.textContent = "✏️";
    editBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      e.preventDefault();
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

  // Keyboard activation (Enter/Space) is handled natively by <a> for links.
  // We only need to ensure the link is focusable (tabIndex=0 above).
  // No custom click handler needed — the browser handles navigation via href.
  return card;
}

/** Container kind the browse card labels: `"av1"` for an AV1/Matroska
 *  rendition, `"zmbc"` for the lossless ZMBV container. The catalog's
 *  `media_type` decides; an entry that predates it falls back to the URL
 *  suffix (only an AV1 rendition keeps the `.mkv` key) and otherwise to
 *  `"zmbc"`, which is what an absent `media_type` means. */
function entryMediaKind(entry: ManifestEntry): "zmbc" | "av1" {
  if (entry.mediaType === "av1_mkv") return "av1";
  if (entry.mediaType === "zmbc") return "zmbc";
  return /\.mkv$/i.test(entry.url) ? "av1" : "zmbc";
}

/** Badge-row HTML: container kind (ZMBC / AV1), platform badge(s) (blue),
 *  type (gold), release year (green). Empty string when nothing applies. */
function cardBadgesHtml(
  media: "zmbc" | "av1",
  platforms: string[],
  type: string | undefined,
  year: string | null,
): string {
  const badges: string[] = [
    media === "av1"
      ? `<span class="card-badge media av1" title="AV1 + Opus Matroska rendition">AV1</span>`
      : `<span class="card-badge media zmbc" title="Lossless ZMBV container">ZMBC</span>`,
  ];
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

  // Metadata badges: container kind, platform(s) (blue), type (gold),
  // release year (green).
  const badgesHtml = cardBadgesHtml(
    entryMediaKind(me),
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

/** One-decimal popularity string ("1.0"), tolerant of string values from
 *  the catalog DB — `ManifestEntry.popularity` is declared a number but the
 *  manifest can carry it as a string, and calling `.toFixed()` on the string
 *  throws a TypeError that renderBrowse's `.catch` swallows, showing the
 *  offline page. Empty when absent or unparseable. */
function formatPopularity(popularity: unknown): string {
  const n = Number(popularity);
  return Number.isFinite(n) ? n.toFixed(1) : "";
}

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
  // Callers interpolate this into innerHTML, and the manifest fields
  // are typed but not validated (a string width passes the truthy checks).
  return escapeHtml(parts.join(" · "));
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
            <div id="settings-slot"></div>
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
