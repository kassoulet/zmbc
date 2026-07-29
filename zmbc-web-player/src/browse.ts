/**
 * Browse view — landing page that lists available captures as cards.
 *
 * Draws from two sources:
 *  1. Remote entries listed in `manifest.json`
 *  2. Local entries stored in IndexedDB (added via encode page or drag-drop)
 *
 * Features: text search, category filters (platform, type, group),
 * active filter chips, result count.
 */

import { navigate } from "./router";
import { loadManifest, ManifestEntry } from "./manifest";
import { Decoder, ZmbcMetadata } from "zmbc-web-player-shared/decoder";
import { setupDropZone } from "zmbc-web-player-shared/dom-helpers";
import { escapeHtml } from "zmbc-web-player-shared/dom";
import { canvasToDataURL } from "zmbc-web-player-shared/image-format";
import { pixelFormatShortLabel } from "zmbc-web-player-shared/format-helpers";
import {
  listVideos,
  getVideoUrl,
  removeVideo,
  addVideo,
  StoredVideoSummary,
} from "./storage";
import {
  getBrowsePreferences,
  saveBrowsePreferences,
  hasWatched,
} from "zmbc-web-player-shared/user-preferences";

/** Track all blob URLs created by this module so they can be revoked
 *  when the browse view is torn down. */
let _activeBlobUrls: string[] = [];

function trackBlobUrl(url: string): void {
  _activeBlobUrls.push(url);
}

function untrackBlobUrl(url: string): void {
  _activeBlobUrls = _activeBlobUrls.filter((u) => u !== url);
}

function revokeAllBlobUrls(): void {
  for (const url of _activeBlobUrls) {
    URL.revokeObjectURL(url);
  }
  _activeBlobUrls = [];
}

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
  try {
    const decoder = new Decoder();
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
  }
}

/** Generate a thumbnail for a local stored-video card by decoding
 *  frame 0 from the .zmbc blob URL. */
async function loadLocalThumbnail(
  imgEl: HTMLImageElement,
  blobUrl: string,
): Promise<void> {
  await loadThumbnail(blobUrl, imgEl);
}

// ── Filter state ───────────────────────────────────────────────────────

interface FilterState {
  query: string;
  platforms: string[];
  types: string[];
  groups: string[];
  visibility: string; // "public" | "unlisted" | "private" | "all"
}

let _filterState: FilterState = { query: "", platforms: [], types: [], groups: [], visibility: "public" };

// ── Render ─────────────────────────────────────────────────────────────

export function renderBrowse(container: HTMLElement): void {
  // Clean up any blob URLs from a previous browse render.
  revokeAllBlobUrls();
  // Restore saved filter preferences, falling back to defaults.
  const savedPrefs = getBrowsePreferences();
  _filterState = {
    query: savedPrefs.query ?? "",
    platforms: savedPrefs.platforms ?? [],
    types: savedPrefs.types ?? [],
    groups: savedPrefs.groups ?? [],
    visibility: (["public", "unlisted", "private", "all"] as const).includes(savedPrefs.visibility as any)
      ? savedPrefs.visibility as "public" | "unlisted" | "private" | "all"
      : "public",
  };

  // Stash the cleanup function so the router can call it when
  // navigating away (prevents blob URL leaks, stops featured auto-advance,
  // and clears card hover animation timers).
  (container as any).__browseCleanup = () => {
    revokeAllBlobUrls();
    if (_featuredInterval) {
      clearInterval(_featuredInterval);
      _featuredInterval = null;
    }
    // Clear any active card hover animation timers.
    const cards = container.querySelectorAll(".card");
    for (const card of cards) {
      const timer = (card as any).__animTimer;
      if (timer !== null && timer !== undefined) {
        clearInterval(timer);
      }
    }
    // Clear any pending status banner auto-hide timers.
    for (const t of _importStatusTimers) clearTimeout(t);
    _importStatusTimers = [];
    hideImportStatus();
  };

  container.innerHTML = `
    <div class="browse">
      <header class="browse-header">
        <div class="browse-header-top">
          <h1>
            <span class="logo-3d">ZMBC</span>
            <span class="logo-sub">.stream</span>
          </h1>
          <nav class="browse-nav">
            <a href="#/player" class="nav-link">▶ Player</a>
            <a href="#/encode" class="nav-link">⚡ Encode</a>
            <a href="#/studio" class="nav-link">✏️ Studio</a>
            <a href="#/upload" class="nav-link nav-link-accent">⬆ Upload</a>
            <a href="#/about" class="nav-link">ℹ️ About</a>
          </nav>
        </div>
        <p class="tagline">Lossless video streaming</p>
      </header>

      <div class="browse-import" id="browse-import">
        <div class="drop-zone-mini" id="browse-drop">
          <span class="drop-icon-mini">⬇</span>
          <span>Drop <code>.zmbc</code> or <code>.avi</code> files here to add to collection</span>
          <input type="file" id="browse-file-input" accept=".zmbc,.avi" multiple
                 class="file-input" aria-label="Import .zmbc or .avi files" />
        </div>
        <!-- Status banner + progress bar for AVI transcoding -->
        <div id="browse-import-status" class="browse-import-status" hidden></div>
        <div id="browse-import-progress" class="browse-import-progress" hidden>
          <div class="browse-import-progress-track">
            <div class="browse-import-progress-fill" id="browse-import-progress-fill"></div>
          </div>
          <span class="browse-import-progress-pct" id="browse-import-progress-pct">0%</span>
        </div>
      </div>

      <!-- ── Featured hero section ── -->
      <div class="featured-section" id="featured-section"></div>

      <!-- ── Filter bar ── -->
      <div class="filter-bar" id="filter-bar">
        <div class="filter-search">
          <span class="filter-search-icon">🔍</span>
          <input type="text" id="filter-search-input"
                 class="filter-search-input"
                 placeholder="Search demos by title, group, platform…"
                 aria-label="Search demos" />
          <button id="filter-clear-search" class="filter-clear-btn" aria-label="Clear search">✕</button>
        </div>
        <div class="filter-visibility" id="filter-visibility">
            <button class="vis-pill active" data-vis="public">🌐 Public</button>
            <button class="vis-pill" data-vis="unlisted">🔗 Unlisted</button>
            <button class="vis-pill" data-vis="private">🔒 Private</button>
            <button class="vis-pill" data-vis="all">All</button>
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
        </div>
        <div class="filter-active" id="filter-active"></div>
        <div class="filter-count" id="filter-count"></div>
      </div>

      <div class="browse-grid" id="grid">
        <div class="loading">Loading…</div>
      </div>
    </div>
  `;

  const grid = document.getElementById("grid")!;
  const featuredContainer = document.getElementById("featured-section");
  bindImport(container);

  Promise.all([
    loadManifest().catch(() => ({ version: 1, entries: [] as ManifestEntry[], title: undefined, description: undefined })),
    listVideos().catch(() => [] as StoredVideoSummary[]),
  ])
    .then(([manifest, localVideos]) => {
      applyHeader(manifest.title, manifest.description);

      // Separate featured entries.
      const featuredEntries = manifest.entries.filter((e) => e.featured);

      // Build all cards (visibility filtering happens in applyFilters).
      const allEntries: { card: HTMLElement; entry: ManifestEntry | StoredVideoSummary }[] = [];
      for (const entry of manifest.entries) {
        allEntries.push({ card: makeManifestCard(entry), entry });
      }
      for (const video of localVideos) {
        allEntries.push({ card: makeLocalCard(video), entry: video });
      }

      if (allEntries.length === 0) {
        grid.innerHTML = renderEmpty();
        return;
      }

      // Render featured hero section if there are featured entries.
      if (featuredContainer && featuredEntries.length > 0) {
        renderFeaturedSection(featuredContainer, featuredEntries);
      } else if (featuredContainer) {
        featuredContainer.style.display = "none";
      }

      // Store all entries on the grid for filtering.
      (grid as any).__allEntries = allEntries;
      grid.innerHTML = "";
      allEntries.forEach(({ card }) => grid.appendChild(card));

      // Build filter options from manifest entries.
      buildFilterOptions(manifest.entries);
      bindFilters(grid);
      applyFilters(grid);
    })
    .catch((err) => {
      grid.innerHTML = renderError(err);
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
    if (entry.platform) badges.push(entry.platform);
    if (entry.type) badges.push(entry.type);
    if (entry.group) badges.push(entry.group);
    const badgesHtml = badges.length
      ? `<div class="featured-badges">${badges.map((b) => `<span>${escapeHtml(b)}</span>`).join("")}</div>`
      : "";
    const ratingHtml = entry.popularity
      ? `<span class="featured-rating">★ ${entry.popularity.toFixed(1)}</span>`
      : "";
    return `<div class="featured-slide" data-url="${escapeHtml(entry.url)}" data-index="${idx}" role="button" tabindex="0">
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

  // Click slide to watch.
  slides.forEach((slide) => {
    const url = (slide as HTMLElement).dataset.url;
    slide.addEventListener("click", () => {
      if (url) navigate(`/watch?url=${encodeURIComponent(url)}`);
    });
    slide.addEventListener("keydown", (e: Event) => {
      const ke = e as KeyboardEvent;
      if (ke.key === "Enter" || ke.key === " ") {
        ke.preventDefault();
        if (url) navigate(`/watch?url=${encodeURIComponent(url)}`);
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

  for (const e of entries) {
    if (e.platform) platforms.add(e.platform);
    if (e.type) types.add(e.type);
    if (e.group) groups.add(e.group);
  }

  const sorted = (set: Set<string>) => Array.from(set).sort((a, b) => a.localeCompare(b));

  populateMenu("filter-platform-menu", sorted(platforms), "platforms");
  populateMenu("filter-type-menu", sorted(types), "types");
  populateMenu("filter-group-menu", sorted(groups), "groups");
}

function populateMenu(menuId: string, items: string[], stateKey: keyof FilterState): void {
  const menu = document.getElementById(menuId);
  if (!menu) return;

  const allLabel = document.createElement("label");
  allLabel.className = "filter-option";
  const allRadio = document.createElement("input");
  allRadio.type = "radio";
  allRadio.name = menuId;
  allRadio.value = "";
  allRadio.checked = true;
  allRadio.className = "filter-radio";
  allRadio.addEventListener("change", () => {
    (_filterState as any)[stateKey] = [];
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

  // Dropdown toggles — close on outside click
  document.addEventListener("click", (e) => {
    const target = e.target as HTMLElement;
    if (target.closest(".filter-dropdown")) return;
    document.querySelectorAll(".filter-dropdown.open").forEach((el) => el.classList.remove("open"));
  });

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

  // Visibility pill buttons
  document.querySelectorAll(".vis-pill").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      const pill = e.currentTarget as HTMLElement;
      const vis = pill.dataset.vis || "public";
      if (vis === _filterState.visibility) return;
      _filterState.visibility = vis;
      document.querySelectorAll(".vis-pill").forEach((p) => p.classList.remove("active"));
      pill.classList.add("active");
      _chipDirty = true;
      applyFilters(grid);
    });
  });
}

function applyFilters(grid: HTMLElement): void {
  const allEntries: { card: HTMLElement; entry: ManifestEntry | StoredVideoSummary }[] =
    (grid as any).__allEntries || [];

  // Persist current filter state to localStorage.
  saveBrowsePreferences({
    query: _filterState.query,
    platforms: _filterState.platforms,
    types: _filterState.types,
    groups: _filterState.groups,
    visibility: _filterState.visibility as "public" | "unlisted" | "private" | "all",
  });
  const query = _filterState.query.toLowerCase();
  const platforms = _filterState.platforms;
  const types = _filterState.types;
  const groups = _filterState.groups;

  let matchCount = 0;

  for (const { card, entry } of allEntries) {
    const title = (entry.title || "").toLowerCase();
    const desc = ((entry as ManifestEntry).description || "").toLowerCase();
    const group = ((entry as ManifestEntry).group || "").toLowerCase();
    const platform = ((entry as ManifestEntry).platform || "").toLowerCase();
    const type = ((entry as ManifestEntry).type || "").toLowerCase();

    // Text search
    let visible = true;
    if (query) {
      visible =
        title.includes(query) ||
        desc.includes(query) ||
        group.includes(query) ||
        platform.includes(query) ||
        type.includes(query);
    }

    // Platform filter
    if (visible && platforms.length > 0) {
      visible = platforms.some((p) => platform === p.toLowerCase());
    }

    // Type filter
    if (visible && types.length > 0) {
      visible = types.some((t) => type === t.toLowerCase());
    }

    // Group filter
    if (visible && groups.length > 0) {
      visible = groups.some((g) => group === g.toLowerCase());
    }

    // Visibility filter
    const visFilter = _filterState.visibility;
    if (visible && visFilter !== "all") {
      const entryVis = (entry as any).visibility;
      const effectiveVis = entryVis || "public";
      visible = effectiveVis === visFilter;
    }

    card.classList.toggle("filter-hidden", !visible);
    if (visible) matchCount++;
  }

  // Update count badge
  updateCount(allEntries.length, matchCount);

  // Update active filter chips
  updateActiveChips();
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

  // Visibility chip (show only when not "public", the default)
  if (_filterState.visibility !== "public") {
    const visLabel =
      _filterState.visibility === "all" ? "All visibilities" :
      _filterState.visibility === "unlisted" ? "🔗 Unlisted" :
      _filterState.visibility === "private" ? "🔒 Private" :
      _filterState.visibility;
    chips.push({ label: visLabel, category: "visibility", value: _filterState.visibility });
  }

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

      if (category === "visibility") {
        // Visibility is a single-value filter, not an array.
        _filterState.visibility = "public";
        document.querySelectorAll(".vis-pill").forEach((p) => p.classList.remove("active"));
        const publicPill = document.querySelector('.vis-pill[data-vis="public"]');
        if (publicPill) publicPill.classList.add("active");
      } else {
        const arr = _filterState[category] as unknown as string[];
        const idx = arr.indexOf(value);
        if (idx !== -1) arr.splice(idx, 1);

        // Uncheck the corresponding checkbox in the dropdown.
        const menuId = `filter-${category}-menu`;
        const menu = document.getElementById(menuId);
        if (menu) {
          const cb = menu.querySelector(`input[value="${escapeHtml(value)}"]`) as HTMLInputElement;
          if (cb) cb.checked = false;
          // If no filters left, check the "All" radio.
          const allRadio = menu.querySelector('input[type="radio"]') as HTMLInputElement;
          if (arr.length === 0 && allRadio) allRadio.checked = true;
        }
      }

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
      _filterState.visibility = "public";

      // Uncheck all checkboxes, re-check all radios.
      document.querySelectorAll(".filter-dropdown-menu").forEach((menu) => {
        menu.querySelectorAll('input[type="checkbox"]').forEach((cb) => ((cb as HTMLInputElement).checked = false));
        const allRadio = menu.querySelector('input[type="radio"]') as HTMLInputElement;
        if (allRadio) allRadio.checked = true;
      });

      // Reset visibility pills.
      document.querySelectorAll(".vis-pill").forEach((p) => p.classList.remove("active"));
      const publicPill = document.querySelector('.vis-pill[data-vis="public"]');
      if (publicPill) publicPill.classList.add("active");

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

  const thumbHtml = entry.thumbnail
    ? `<img class="card-thumb" src="${encodeURI(entry.thumbnail)}" alt="" loading="lazy">`
    : `<div class="card-thumb placeholder">▶</div>`;

  card.innerHTML = cardInnerHtml(entry, thumbHtml);

  // Edit button overlay
  const editBtn = document.createElement("button");
  editBtn.className = "card-edit";
  editBtn.title = "Edit metadata";
  editBtn.setAttribute("aria-label", `Edit metadata for ${escapeHtml(entry.title)}`);
  editBtn.textContent = "✏️";
  editBtn.addEventListener("click", (e) => {
    e.stopPropagation();
    navigate(`/studio?url=${encodeURIComponent(entry.url)}`);
  });
  card.appendChild(editBtn);

  const imgEl = card.querySelector(".card-thumb") as HTMLImageElement | null;
  if (imgEl && imgEl.classList.contains("placeholder")) {
    loadThumbnail(entry.url, imgEl).then((meta) => {
      if (meta) enhanceCardWithMetadata(card, meta, entry);
    });
  }

  const open = () => navigate(`/watch?url=${encodeURIComponent(entry.url)}`);
  bindCardClick(card, open);
  return card;
}

function makeLocalCard(video: StoredVideoSummary): HTMLElement {
  const card = document.createElement("div");
  card.className = "card local";
  card.setAttribute("role", "button");
  card.tabIndex = 0;

  const thumbHtml = `<div class="card-thumb placeholder">▶</div>`;

  card.innerHTML =
    cardInnerHtml(video, thumbHtml) +
    `<button class="card-delete" title="Remove from collection" aria-label="Remove ${escapeHtml(video.title)}">✕</button>`;

  // Edit button overlay (added after blob URL resolves below)
  const editBtn = document.createElement("button");
  editBtn.className = "card-edit";
  editBtn.title = "Edit metadata";
  editBtn.setAttribute("aria-label", `Edit metadata for ${escapeHtml(video.title)}`);
  editBtn.textContent = "✏️";
  editBtn.addEventListener("click", (e) => {
    e.stopPropagation();
    // Navigate to studio with blob URL
    const blobUrl = (card as any).__blobUrl as string | undefined;
    if (blobUrl) {
      navigate(`/studio?url=${encodeURIComponent(blobUrl)}`);
    }
  });
  card.appendChild(editBtn);

  // Generate a blob URL for this local video.
  getVideoUrl(video.id).then((blobUrl) => {
    if (!blobUrl) {
      // IndexedDB read failed — mark the card as broken.
      card.classList.add("card-error");
      card.setAttribute("role", "presentation");
      card.removeAttribute("tabIndex");
      return;
    }
    // Store the blob URL for later cleanup.
    (card as any).__blobUrl = blobUrl;
    trackBlobUrl(blobUrl);

    // Lazy-load thumbnail.
    const imgEl = card.querySelector(".card-thumb") as HTMLImageElement | null;
    if (imgEl?.classList.contains("placeholder")) {
      loadLocalThumbnail(imgEl, blobUrl).catch(() => {});
    }

    const open = () => navigate(`/watch?url=${encodeURIComponent(blobUrl)}`);
    bindCardClick(card, open);
  });

  // Delete button — revoke blob URL on removal.
  const deleteBtn = card.querySelector(".card-delete") as HTMLButtonElement | null;
  if (deleteBtn) {
    deleteBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      const blobUrl = (card as any).__blobUrl as string | undefined;
      if (blobUrl) {
        URL.revokeObjectURL(blobUrl);
        untrackBlobUrl(blobUrl);
      }
      removeVideo(video.id).then(() => {
        card.remove();
        // Remove from all entries store.
        const grid = document.getElementById("grid");
        if (grid) {
          const allEntries = (grid as any).__allEntries as any[] || [];
          const idx = allEntries.findIndex((e: any) => e.entry === video);
          if (idx !== -1) allEntries.splice(idx, 1);
          // Update count.
          const total = allEntries.length;
          const visible = allEntries.filter((e: any) => !e.card.classList.contains("filter-hidden")).length;
          updateCount(total, visible);
        }
        // If no cards remain, show empty state.
        if (grid && grid.querySelectorAll(".card:not(.filter-hidden)").length === 0) {
          grid.innerHTML = renderEmpty();
        }
      }).catch(() => {});
    });
  }

  return card;
}

function cardInnerHtml(
  entry: ManifestEntry | StoredVideoSummary,
  thumbHtml: string,
): string {
  const me = entry as ManifestEntry;
  const tags: string[] = me.tags || [];
  const tagsHtml = tags.length
    ? `<div class="card-tags">${tags
        .map((tag) => `<span class="tag">${escapeHtml(tag)}</span>`)
        .join("")}</div>`
    : "";

  // Additional metadata badges for richer cards.
  const badges: string[] = [];
  if (me.platform) badges.push(`<span class="card-badge platform">${escapeHtml(me.platform)}</span>`);
  if (me.type) badges.push(`<span class="card-badge type">${escapeHtml(me.type)}</span>`);

  const badgesHtml = badges.length ? `<div class="card-badges">${badges.join("")}</div>` : "";

  // Visibility badge
  const visibility = (entry as any).visibility;
  const visBadgeHtml = (visibility && visibility !== "public")
    ? `<span class="card-visibility-badge vis-${visibility}">${
        visibility === "unlisted" ? "🔗 Unlisted" : "🔒 Private"
      }</span>`
    : "";

  // Group attribution.
  const groupHtml = me.group
    ? `<span class="card-group">by ${escapeHtml(me.group)}</span>`
    : "";

  return `
    ${thumbHtml}
    <div class="card-body">
      ${badgesHtml}
      ${visBadgeHtml}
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

// ── Import .zmbc files ─────────────────────────────────────────────────

function bindImport(container: HTMLElement): void {
  const dropZone = document.getElementById("browse-drop")!;
  const fileInput = document.getElementById("browse-file-input") as HTMLInputElement;

  setupDropZone(dropZone, {
    onDrop: (files) => {
      if (files) importFiles(files, container);
    },
  });
  dropZone.addEventListener("click", () => fileInput.click());
  fileInput.addEventListener("change", () => {
    if (fileInput.files) importFiles(fileInput.files, container);
    fileInput.value = "";
  });
}

async function importFiles(fileList: FileList, container: HTMLElement): Promise<void> {
  const grid = document.getElementById("grid")!;
  // Remove empty state if present.
  if (grid.querySelector(".empty")) {
    grid.innerHTML = "";
  }

  for (const file of fileList) {
    const ext = file.name.split(".").pop()?.toLowerCase() || "";

    if (ext === "avi") {
      await transcodeAndImportAvi(file);
      continue;
    }

    if (ext !== "zmbc") continue;

    const blob = new Blob([file], { type: "application/octet-stream" });
    const baseName = file.name.replace(/\.zmbc$/i, "");

    // Extract metadata by decoding the header.
    let meta: {
      width: number; height: number; frameCount: number;
      framerateNum: number; framerateDen: number;
      pixelFormat: number; compression: number; audioCodec: number;
    } | null = null;

    try {
      const blobUrl = URL.createObjectURL(blob);
      const decoder = new Decoder();
      const header = await decoder.loadStreaming(blobUrl);
      URL.revokeObjectURL(blobUrl);
      meta = {
        width: header.width,
        height: header.height,
        frameCount: decoder.frameCount,
        framerateNum: header.framerate_num,
        framerateDen: header.framerate_den,
        pixelFormat: header.pixel_format,
        compression: header.compression,
        audioCodec: header.audio_codec,
      };
    } catch {
      // Proceed without metadata if header can't be read.
    }

    try {
      const summary = await addVideo({
        title: baseName,
        description: "",
        tags: [],
        zmbcBlob: blob,
        thumbnailBlob: null,
        thumbnailMime: "",
        fileSize: blob.size,
        width: meta?.width ?? 0,
        height: meta?.height ?? 0,
        frameCount: meta?.frameCount ?? 0,
        framerateNum: meta?.framerateNum ?? 1,
        framerateDen: meta?.framerateDen ?? 1,
        pixelFormat: meta?.pixelFormat ?? 0,
        compression: meta?.compression ?? 0,
        audioCodec: meta?.audioCodec ?? 0,
        visibility: "public",
      });

      const card = makeLocalCard(summary);

      // Add to the all-entries store.
      const allEntries = (grid as any).__allEntries as any[] || [];
      allEntries.push({ card, entry: summary });

      grid.appendChild(card);
    } catch (err) {
      console.error(`Failed to save "${file.name}" to collection:`, err);
      // Continue with remaining files.
    }
  }
}

// ── AVI transcode & import ────────────────────────────────────────────

/** Keep track of status banner auto-hide timers so they can be cleared on route change. */
let _importStatusTimers: ReturnType<typeof setTimeout>[] = [];

function showImportStatus(html: string, className: string = "info", progressPct?: number): void {
  const el = document.getElementById("browse-import-status");
  if (!el) return;
  el.innerHTML = html;
  el.className = `browse-import-status ${className}`;
  el.hidden = false;

  // Update progress bar if a percentage is provided (and status is "progress").
  const progressFill = document.getElementById("browse-import-progress-fill");
  const progressPctEl = document.getElementById("browse-import-progress-pct");
  const progressWrap = document.getElementById("browse-import-progress");
  if (progressFill && progressPctEl && progressWrap) {
    if (className === "progress" && progressPct !== undefined) {
      progressWrap.hidden = false;
      progressFill.style.width = `${Math.round(progressPct * 100)}%`;
      progressPctEl.textContent = `${Math.round(progressPct * 100)}%`;
    } else {
      progressWrap.hidden = true;
      progressFill.style.width = "0%";
    }
  }
}

function hideImportStatus(): void {
  const el = document.getElementById("browse-import-status");
  if (el) {
    el.hidden = true;
    el.innerHTML = "";
  }
  const progressWrap = document.getElementById("browse-import-progress");
  if (progressWrap) {
    progressWrap.hidden = true;
  }
}

/**
 * Transcode an .avi file to .zmbc and add it to the local collection.
 * Uses the same encode-worker.ts Web Worker as the Encode page.
 */
async function transcodeAndImportAvi(file: File): Promise<void> {
  const grid = document.getElementById("grid")!;

  const baseName = file.name.replace(/\.avi$/i, "");
  showImportStatus(
    `<span class="browse-import-spinner"></span> Transcoding <strong>${escapeHtml(file.name)}</strong>…`,
    "progress",
    0,  // Start progress bar at 0%
  );

  try {
    const bytes = new Uint8Array(await file.arrayBuffer());

    // Encode via worker (same worker the encode page uses).
    const zmbcBytes = await new Promise<Uint8Array>((resolve, reject) => {
      const worker = new Worker(
        new URL("./encode-worker.ts", import.meta.url),
        { type: "module" },
      );

      worker.onmessage = (e) => {
        const msg = e.data;
        switch (msg.type) {
          case "progress":
            // Update the progress bar with per-GOP progress.
            showImportStatus(
              `<span class="browse-import-spinner"></span> Transcoding <strong>${escapeHtml(file.name)}</strong>…`,
              "progress",
              msg.progress,
            );
            break;
          case "result":
            resolve(msg.zmbcBytes as Uint8Array);
            break;
          case "error":
            reject(new Error(msg.message || "Transcode failed"));
            break;
        }
        worker.terminate();
      };

      worker.onerror = (err) => {
        reject(new Error(err.message || "Worker error"));
        worker.terminate();
      };

      worker.postMessage({
        type: "encode",
        aviBytes: bytes,
        compressionMode: 1, // zstd
        zstdLevel: 19,
        gopSize: 256,
      });
    });

    showImportStatus(
      `<span class="browse-import-check">✓</span> Saving <strong>${escapeHtml(baseName)}</strong> to collection…`,
      "progress",
    );

    // Save to local collection.
    const blob = new Blob([zmbcBytes as BlobPart], { type: "application/octet-stream" });

    let meta: {
      width: number; height: number; frameCount: number;
      framerateNum: number; framerateDen: number;
      pixelFormat: number; compression: number; audioCodec: number;
    } | null = null;

    try {
      const blobUrl = URL.createObjectURL(blob);
      const decoder = new Decoder();
      const header = await decoder.loadStreaming(blobUrl);
      URL.revokeObjectURL(blobUrl);
      meta = {
        width: header.width,
        height: header.height,
        frameCount: decoder.frameCount,
        framerateNum: header.framerate_num,
        framerateDen: header.framerate_den,
        pixelFormat: header.pixel_format,
        compression: header.compression,
        audioCodec: header.audio_codec,
      };
    } catch {
      // Proceed without metadata if header can't be read.
    }

    const summary = await addVideo({
      title: baseName,
      description: "",
      tags: [],
      zmbcBlob: blob,
      thumbnailBlob: null,
      thumbnailMime: "",
      fileSize: blob.size,
      width: meta?.width ?? 0,
      height: meta?.height ?? 0,
      frameCount: meta?.frameCount ?? 0,
      framerateNum: meta?.framerateNum ?? 1,
      framerateDen: meta?.framerateDen ?? 1,
      pixelFormat: meta?.pixelFormat ?? 0,
      compression: meta?.compression ?? 0,        audioCodec: meta?.audioCodec ?? 0,
        visibility: "public",
      });

    // Add card to grid.
    const card = makeLocalCard(summary);
    const allEntries = (grid as any).__allEntries as any[] || [];
    allEntries.push({ card, entry: summary });
    grid.appendChild(card);

    showImportStatus(
      `✓ Transcoded <strong>${escapeHtml(file.name)}</strong> → <strong>${escapeHtml(baseName)}.zmbc</strong> and saved to collection.`,
      "success",
    );

    // Auto-hide the status after a few seconds. Timer gets cleared on route change.
    _importStatusTimers.push(setTimeout(hideImportStatus, 5000));
  } catch (e: any) {
    showImportStatus(
      `✗ Failed to transcode <strong>${escapeHtml(file.name)}</strong>: ${escapeHtml(e.message || "Unknown error")}`,
      "error",
    );
    _importStatusTimers.push(setTimeout(hideImportStatus, 8000));
  }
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
  return `
    <div class="empty">
      <p>Your collection is empty.</p>
      <p>Drop <code>.zmbc</code> files above, or <a href="#/encode">encode an AVI</a> to get started.</p>
    </div>
  `;
}

function renderError(err: Error): string {
  return `
    <div class="empty error">
      <p>Could not load collection.</p>
      <p class="error-detail">${escapeHtml(err.message)}</p>
    </div>
  `;
}
