/**
 * Entry point for the browse-and-watch web player.
 *
 * The app uses a tiny hash router. The default route renders the browse
 * grid from the catalog API; `#/watch?url=...` opens the player for a
 * single capture. `#/watch?id=...` (or `#/studio?id=...`) opens by the
 * entry's stable video id, resolving through the catalog manifest.
 */

import "./style.css";
import "./signal.css";
import { router, navigate, routeHref, beginNavigation } from "./router";
import { loadEntryById } from "./manifest";
import { renderBrowse, type BrowseUrlFilters } from "./browse";
import { renderWatch } from "./watch";
import { Player } from "./simple-player";
import { isAv1MatroskaUrl } from "./av1-probe";
import { toggleTheme, getCurrentTheme } from "zmbc-web-player-shared/theme";
import { resolveFetchPolicy } from "zmbc-web-player-shared/fetch-policy";
import { initColour, getCurrentColour, setColour, VALID_PRESETS, PRESET_LABELS, PRESET_SWATCH } from "zmbc-web-player-shared/colour";
import { escapeHtml } from "zmbc-web-player-shared/dom";
import { gitCommit, gitCommitUrl, appVersion } from "virtual:zmbc-versions";
import { isCrtEnabled, isUploadEnabled, isStudioEnabled, isLandingMode } from "./features";
import { apiFetch, getCurrentUser } from "./auth";
import { apiBase } from "./media-base";
import { crtOptionsHtml, scaleOptionsHtml } from "zmbc-web-player-shared/display-controls";

// Lazy-loaded route modules (bundle splitting by route).
// These are only imported when the user navigates to the corresponding route.
let encodeModule: typeof import("./encode") | null = null;
let studioModule: typeof import("./studio") | null = null;
let uploadModule: typeof import("./upload") | null = null;
let stressModule: typeof import("./stress") | null = null;
let aboutModule: typeof import("./about") | null = null;
let adminModule: typeof import("./admin") | null = null;
let landingModule: typeof import("./landing") | null = null;

async function loadEncode(): Promise<typeof import("./encode")> {
  if (!encodeModule) encodeModule = await import("./encode");
  return encodeModule;
}
async function loadStudio(): Promise<typeof import("./studio")> {
  if (!studioModule) studioModule = await import("./studio");
  return studioModule;
}
async function loadUpload(): Promise<typeof import("./upload")> {
  if (!uploadModule) uploadModule = await import("./upload");
  return uploadModule;
}
async function loadStress(): Promise<typeof import("./stress")> {
  if (!stressModule) stressModule = await import("./stress");
  return stressModule;
}
async function loadAbout(): Promise<typeof import("./about")> {
  if (!aboutModule) aboutModule = await import("./about");
  return aboutModule;
}
async function loadAdmin(): Promise<typeof import("./admin")> {
  if (!adminModule) adminModule = await import("./admin");
  return adminModule;
}
async function loadLanding(): Promise<typeof import("./landing")> {
  if (!landingModule) landingModule = await import("./landing");
  return landingModule;
}

/** Track the active simple-player instance for cleanup on route change. */
let activeSimplePlayer: Player | null = null;

const SIMPLE_PLAYER_HTML = `
  <div id="viewport">
    <canvas id="canvas"></canvas>
    <div id="drop-zone">
      <div id="drop-icon">⬇</div>
      <div>Drop .zmbc file here</div>
    </div>
  </div>
  <div id="controls">
    <div id="control-bar">
      <button id="btn-play">▶ Play</button>
      <button id="btn-prev">◀</button>
      <button id="btn-next">▶</button>
      <input type="range" id="scrubber" min="0" max="100" value="0" />
      <span id="frame-info">Frame 0 / 0</span>
      <span id="res-info"></span>
      <!-- Prominent scale-method selector in the transport row (moved out
           of the load section below): how the low-res frame is upscaled
           to fill the viewport. -->
      <div class="scale-method" title="How the low-res frame is upscaled to the viewport">
        <label for="sel-scale" class="scale-method-label">Scale method</label>
        <select id="sel-scale" class="control-select" title="Scale method (S)">
          ${scaleOptionsHtml()}
        </select>
        <button id="btn-aspect" class="control-btn aspect-btn" hidden></button>
      </div>
    </div>
    <div id="status">
      <span id="status-text">Drop a .zmbc file or load via URL</span>
    </div>
    <div id="load-section">
      <input type="file" id="file-input" accept=".zmbc" multiple />
      <label for="file-input" id="file-label">Choose .zmbc file</label>
      <input type="text" id="url-input" placeholder="https://example.com/demo.zmbc" />
      <button id="btn-load-url">Load URL</button>
      <button id="btn-export-png" title="Export all frames as ZIP of PNGs">📦 Export PNGs</button>
      <button id="btn-fullscreen" class="control-btn" title="Toggle Fullscreen (F)" aria-label="Toggle Fullscreen">⛶</button>
      <label for="s-volume" class="volume-label" id="s-volume-label" title="Volume">🔊</label>
      <input type="range" id="s-volume" class="volume-slider" min="0" max="1" step="0.05" value="1" title="Volume">
      ${isCrtEnabled() ? `<label class="crt-label" for="sel-crt">CRT:</label>
      <select id="sel-crt" title="CRT emulation (C)">
        ${crtOptionsHtml()}
      </select>
      <button id="btn-crt-settings" class="control-btn" title="CRT Deluxe settings" aria-label="CRT Deluxe settings" hidden>⚙</button>
      <div id="s-crt-panel" class="crt-panel" hidden></div>` : ""}
    </div>
  </div>
  <div id="playlist">
    <div id="playlist-header">
      <span>Playlist</span>
      <button id="btn-clear-playlist" title="Clear playlist">✕</button>
    </div>
    <div id="playlist-items"></div>
  </div>
  <div id="details-overlay" class="details-overlay" style="display:none"></div>
`;

const app = document.getElementById("app");
if (!app) {
  throw new Error("#app root element not found");
}
// Non-null root for use in closures where TS can't narrow.
const root = app;

/** Drop the inline boot splash (index.html) once the first route has painted
 *  into #app. If JS never runs, the splash simply stays up. */
function hideBootSplashWhenReady(): void {
  const splash = document.getElementById("boot-splash");
  if (!splash) return;
  if (root.childElementCount > 0) {
    splash.remove();
    return;
  }
  const observer = new MutationObserver(() => {
    if (root.childElementCount > 0) {
      observer.disconnect();
      splash.remove();
    }
  });
  observer.observe(root, { childList: true });
}

/** Render a friendly "not available" notice for a disabled feature route. */
function renderFeatureDisabled(
  container: HTMLElement,
  feature: string,
  message: string,
): void {
  container.innerHTML = `
    <div class="browse">
      <div class="empty">
        <p>${message}</p>
        <p><a href="${routeHref("/")}">← Back to the catalog</a></p>
      </div>
    </div>
  `;
}

/** Render the standalone simple-player view (playlist, drag-drop, PNG export).
 *  Accepts an optional `?url=` query to auto-load a capture on startup
 *  (used by the landing page's embedded player demo). */
async function renderSimplePlayer(
  query: URLSearchParams,
  isCurrent: () => boolean,
): Promise<void> {
  const url = query.get("url");
  // An AV1 + Opus Matroska rendition is not a `.zmbc` and the wasm decoder
  // cannot open one, so the route splits on the container's magic bytes before
  // anything is built. The probe is one small range request; the AV1 view then
  // re-reads that same range from the HTTP cache. Anything that is not EBML
  // keeps the `.zmbc` path below, unchanged.
  if (url && (await isAv1MatroskaUrl(url))) {
    if (!isCurrent()) return;
    const { renderAv1Player } = await import("./av1-player");
    if (!isCurrent()) return;
    renderAv1Player(root, url);
    return;
  }
  if (!isCurrent()) return;

  root.innerHTML = SIMPLE_PLAYER_HTML;
  root.className = "simple-player";
  // The Player constructor grabs DOM elements by ID from the template above.
  // Pass the session fetch policy (URL params + saved preference) so the
  // embedded player honours `?gops=`/`?floor=` like the watch view does.
  activeSimplePlayer = new Player(resolveFetchPolicy(query));
  if (url) {
    // Auto-load the requested capture (bundled demo for the landing page;
    // any URL works). Loading happens after the decoder worker spawns.
    activeSimplePlayer.loadUrl(url);
  }
}

/** Tear down the AV1 `/player` view, when that is what the route mounted. */
function destroyAv1Player(): void {
  if ((root as any).__av1Cleanup) {
    (root as any).__av1Cleanup();
    delete (root as any).__av1Cleanup;
  }
}

/** Clean up the active simple-player instance before navigating away. */
function destroySimplePlayer(): void {
  if (activeSimplePlayer) {
    activeSimplePlayer.destroy();
    activeSimplePlayer = null;
  }
}

/** Render the browse grid, honouring the URL state (#/browse?page=N&q=…
 *  &platform=…&type=…&group=…&uploader=…&party=…&year=…, also accepted on
 *  #/). The grid clamps the page and validates the filter values. */
function renderBrowseRoute(query: URLSearchParams): void {
  const raw = query.get("page");
  const parsed = raw === null ? NaN : parseInt(raw, 10);

  const filters: BrowseUrlFilters = {};
  const q = query.get("q");
  if (q !== null) filters.query = q;
  const platforms = query.getAll("platform").filter((s) => s.length > 0);
  if (platforms.length > 0) filters.platforms = platforms;
  const types = query.getAll("type").filter((s) => s.length > 0);
  if (types.length > 0) filters.types = types;
  const groups = query.getAll("group").filter((s) => s.length > 0);
  if (groups.length > 0) filters.groups = groups;
  const uploaders = query.getAll("uploader").filter((s) => s.length > 0);
  if (uploaders.length > 0) filters.uploaders = uploaders;
  const parties = query.getAll("party").filter((s) => s.length > 0);
  if (parties.length > 0) filters.parties = parties;
  const years = query.getAll("year").filter((s) => s.length > 0);
  if (years.length > 0) filters.years = years;

  root.classList.add("browse");
  renderBrowse(root, {
    page: Number.isFinite(parsed) && parsed >= 1 ? parsed : undefined,
    filters: Object.keys(filters).length > 0 ? filters : undefined,
  });
}

/** A route chunk failed to import — typically a stale hashed chunk after a
 *  redeploy. A full reload fetches the current index.html and chunk names. */
function renderChunkLoadError(e: unknown): void {
  console.error("route chunk failed to load", e);
  root.className = "browse";
  root.innerHTML = `
    <div class="browse">
      <div class="empty">
        <p>This page failed to load — the site may have been updated.</p>
        <p><button type="button" id="chunk-reload">Reload</button></p>
      </div>
    </div>
  `;
  root.querySelector("#chunk-reload")?.addEventListener("click", () => location.reload());
}

router.onRoute(async (path, query) => {
  const isCurrent = beginNavigation();
  /** Await a lazy route chunk; null when a newer navigation started meanwhile
   *  (render nothing) or the import failed (reload prompt shown). */
  const lazy = async <T>(load: () => Promise<T>): Promise<T | null> => {
    try {
      const mod = await load();
      return isCurrent() ? mod : null;
    } catch (e) {
      if (isCurrent()) renderChunkLoadError(e);
      return null;
    }
  };
  destroySimplePlayer();
  destroyAv1Player();
  // Call cleanup for any view that registered one (browse, encode, studio,
  // upload, watch, about, stress).
  if ((root as any).__browseCleanup) (root as any).__browseCleanup();
  if ((root as any).__encodeCleanup) (root as any).__encodeCleanup();
  if ((root as any).__uploadCleanup) (root as any).__uploadCleanup();
  if ((root as any).__studioCleanup) (root as any).__studioCleanup();
  if ((root as any).__watchCleanup) (root as any).__watchCleanup();
  if ((root as any).__aboutCleanup) (root as any).__aboutCleanup();
  if ((root as any).__adminCleanup) (root as any).__adminCleanup();
  if ((root as any).__adminVideoCleanup) (root as any).__adminVideoCleanup();
  if ((root as any).__stressCleanup) (root as any).__stressCleanup();
  if ((root as any).__landingCleanup) (root as any).__landingCleanup();
  root.innerHTML = "";
  root.className = "";
  if (path === "/watch") {
    const url = query.get("url");
    const id = query.get("id");
    const shortId = query.get("v");
    if (!url && !id && !shortId) {
      renderBrowse(root);
      return;
    }
    root.classList.add("watch");
    // renderWatch handles all three cases (url, id, v) internally
    renderWatch(root, url || "", query, isCurrent);
  } else if (path === "/encode") {
    root.classList.add("encode-page");
    const m = await lazy(loadEncode);
    if (!m) return;
    m.renderEncode(root).catch((e) => {
      root.innerHTML = `<div class="encode-page"><div class="encode-status error">Error: ${escapeHtml(String(e?.message ?? e))}</div></div>`;
    });
  } else if (path === "/studio") {
    if (!isStudioEnabled()) {
      root.classList.add("browse");
      renderFeatureDisabled(root, "studio", "The studio editor is not available in this deployment.");
      return;
    }
    const url = query.get("url");
    const id = query.get("id");
    if (!url && !id) {
      renderBrowse(root);
      return;
    }
    root.classList.add("studio-page");
    if (url) {
      const m = await lazy(loadStudio);
      if (!m) return;
      m.renderStudio(root, url).catch((e) => {
        root.innerHTML = `<div class="studio-page"><div class="studio-status error">Error: ${escapeHtml(String(e?.message ?? e))}</div></div>`;
      });
    } else {
      // Route by stable video id: resolve through the catalog manifest.
      loadEntryById(id!)
        .then(async (entry) => {
          if (!isCurrent()) return;
          if (entry) {
            const m = await lazy(loadStudio);
            if (!m) return;
            m.renderStudio(root, entry.url).catch((e) => {
              root.innerHTML = `<div class="studio-page"><div class="studio-status error">Error: ${escapeHtml(String(e?.message ?? e))}</div></div>`;
            });
          } else {
            root.innerHTML = "";
            root.className = "";
            renderBrowse(root);
          }
        })
        .catch(() => {
          if (!isCurrent()) return;
          root.innerHTML = "";
          root.className = "";
          renderBrowse(root);
        });
    }
  } else if (path === "/upload") {
    if (!isUploadEnabled()) {
      root.classList.add("browse");
      renderFeatureDisabled(root, "upload", "The upload portal is not available in this deployment.");
      return;
    }
    root.classList.add("upload-page");
    const m = await lazy(loadUpload);
    if (!m) return;
    m.renderUpload(root).catch((e) => {
      root.innerHTML = `<div class="upload-page"><div class="upload-status error">Error: ${escapeHtml(String(e?.message ?? e))}</div></div>`;
    });
  } else if (path === "/stress") {
    root.classList.add("stress");
    const m = await lazy(loadStress);
    if (!m) return;
    m.renderStress(root).catch((e) => {
      root.innerHTML = `<div class="stress"><div class="stress-error">Error: ${escapeHtml(String(e?.message ?? e))}</div></div>`;
    });
  } else if (path === "/about") {
    root.classList.add("about");
    const m = await lazy(loadAbout);
    if (!m) return;
    m.renderAbout(root);
  } else if (path === "/admin-video") {
    // Admin-only, single video: `/admin-video?key=<object key>`. Flat, but no
    // longer for the reason it had to be: the build base is root-absolute
    // (see `BASE` in vite.config.ts), so assets resolve from `/assets/` at any
    // depth. It keeps its one-segment name because that is the URL the admin
    // table links to, not because `/admin/video` would fail to boot.
    root.classList.add("admin");
    const m = await lazy(loadAdmin);
    if (!m) return;
    m.renderAdminVideo(root, query.get("key") || "");
  } else if (path === "/admin") {
    root.classList.add("admin");
    const m = await lazy(loadAdmin);
    if (!m) return;
    m.renderAdmin(root);
  } else if (path === "/player") {
    void renderSimplePlayer(query, isCurrent);
  } else if (path === "/browse") {
    // Explicit browse route — the canonical URL for a shareable page link
    // (#/browse?page=N keeps the paged grid position).
    renderBrowseRoute(query);
  } else if (isLandingMode()) {
    // Landing mode (GitHub Pages): the default route presents ZMBC with
    // embedded player + encoder. No gallery/playlist in this deployment.
    root.classList.add("landing-page");
    const m = await lazy(loadLanding);
    if (!m) return;
    m.renderLanding(root);
  } else {
    // Default route — the browse grid (also honours #/?page=N).
    renderBrowseRoute(query);
  }
});

// ── Menu popup ─────────────────────────────────────────────────────────────

// Initialise accent colour from stored preference (or gold default).
initColour();

/**
 * Menu button (hamburger) — one instance, re-parented into each view's #settings-slot
 * after every route render. Views provide <div id="settings-slot"></div> at
 * the end of their header so the button sits inline with the other header
 * buttons (auth button, back button) instead of floating in the body corner.
 */
const SETTINGS_BTN_ID = "menu-btn";

function createSettingsButton(): HTMLElement {
  const btn = document.createElement("button");
  btn.id = SETTINGS_BTN_ID;
  btn.className = "settings-btn";
  btn.title = "Menu";
  btn.setAttribute("aria-label", "Open menu");
  btn.textContent = "☰";
  btn.addEventListener("click", toggleSettingsPopup);
  return btn;
}

/** Move the menu button into the current view's #settings-slot. Views render
 *  asynchronously (renderEncode etc. are async, and #/watch resolves its
 *  catalog id via a promise), so poll briefly instead of failing when the
 *  slot has not appeared yet. */
export function mountSettingsButton(): void {
  const mount = (): boolean => {
    const slot = document.getElementById("settings-slot");
    if (!slot) return false;
    let btn = document.getElementById(SETTINGS_BTN_ID);
    if (!btn) {
      btn = createSettingsButton();
    }
    if (btn.parentElement !== slot) slot.appendChild(btn);
    return true;
  };

  if (mount()) return;
  let tries = 0;
  const timer = setInterval(() => {
    if (mount() || ++tries >= 20) {
      clearInterval(timer);
      // Headerless view: keep the menu reachable as a fixed body child
      // (top-right corner, as before the slot layout existed).
      if (!mount() && !document.getElementById(SETTINGS_BTN_ID)) {
        const btn = createSettingsButton();
        btn.classList.add("settings-btn-float");
        document.body.appendChild(btn);
      }
    }
  }, 100);
}

// Re-parent the gear after the initial route render.

// Module-level popup state (one popup at a time; closed on route change,
// Escape, and outside clicks).
let popup: HTMLElement | null = null;mountSettingsButton();
router.onRoute(() => {
  closeSettingsPopup();
  mountSettingsButton();
});

/** Populate the footer's version + commit line. The commit hash is baked in
 *  at build time (virtual:zmbc-versions) and linked to its commit page when
 *  the repo URL resolves — mirroring the About page footer. */
renderFooterBuildInfo();
hideBootSplashWhenReady();

function renderFooterBuildInfo(): void {
  const el = document.getElementById("site-footer-build");
  if (!el) return;
  const commitHtml = gitCommit
    ? gitCommitUrl
      ? `<a href="${escapeHtml(gitCommitUrl)}" target="_blank" rel="noopener">${escapeHtml(gitCommit)}</a>`
      : `<code>${escapeHtml(gitCommit)}</code>`
    : "";
  el.innerHTML = `v${appVersion}${commitHtml ? ` · commit ${commitHtml}` : ""}`;
}

function toggleSettingsPopup(): void {
  if (popup) {
    closeSettingsPopup();
  } else {
    openSettingsPopup().catch((e) => console.error("Failed to open settings popup:", e));
  }
}
function closeSettingsPopup(): void {
  if (popup) {
    popup.remove();
    popup = null;
    document.getElementById(SETTINGS_BTN_ID)?.classList.remove("active");
  }
}

/** Open the settings popup, anchored under the gear button wherever it
 *  currently lives in the DOM (it is re-parented per view, so the popup
 *  must follow it). Appends to document.body with position:fixed so the
 *  popup is not clipped by header overflow/fullscreen-stacking contexts. */
async function openSettingsPopup(): Promise<void> {
  const btn = document.getElementById(SETTINGS_BTN_ID);
  if (!btn) return;
  closeSettingsPopup();

  popup = document.createElement("div");
  popup.className = "settings-popup";
  popup.setAttribute("role", "dialog");
  popup.setAttribute("aria-label", "Settings");

  const content = document.createElement("div");
  content.className = "settings-popup-content";

  // ── Header ────────────────────────────────────────────────────────
  const header = document.createElement("div");
  header.className = "settings-popup-header";

  const title = document.createElement("span");
  title.className = "settings-popup-title";
  title.textContent = "Menu";

  const closeBtn = document.createElement("button");
  closeBtn.className = "settings-popup-close";
  closeBtn.textContent = "✕";
  closeBtn.setAttribute("aria-label", "Close menu");
  closeBtn.addEventListener("click", closeSettingsPopup);

  header.appendChild(title);
  header.appendChild(closeBtn);
  content.appendChild(header);

  // Check admin status for current user
  let isAdmin = false;
  const user = await getCurrentUser();
  if (user) {
    try {
      const base = apiBase();
      if (base) {
        const response = await apiFetch(`${base}/api/admin/check`);
        isAdmin = response.ok;
      }
    } catch {
      isAdmin = false;
    }
  }

  // ── Navigate section (moved out of the per-view headers) ────────────
  const NAV_LINKS: Array<{ href: string; label: string }> = [
    { href: "/player", label: "▶ Player" },
    { href: "/encode", label: "⚡ Encode" },
    ...(isStudioEnabled() ? [{ href: "/studio", label: "✏️ Studio" }] : []),
    ...(isUploadEnabled() ? [{ href: "/upload", label: "⬆ Upload" }] : []),
    ...(isAdmin ? [{ href: "/admin", label: "🛡 Admin" }] : []),
    { href: "/about", label: "ℹ️ About" },
  ];

  const navSection = document.createElement("div");
  navSection.className = "settings-popup-section settings-popup-nav";
  for (const link of NAV_LINKS) {
    const a = document.createElement("a");
    a.className = "settings-popup-link";
    if (link.href === "/studio" || link.href === "/upload") a.classList.add("requires-auth");
    // NAV_LINKS are app routes: prefix them with the mount path so they still
    // resolve on a subpath deploy.
    a.href = routeHref(link.href);
    a.textContent = link.label;
    a.addEventListener("click", closeSettingsPopup);
    navSection.appendChild(a);
  }
  content.appendChild(navSection);

  // ── Theme section ──────────────────────────────────────────────
  const themeSection = document.createElement("div");
  themeSection.className = "settings-popup-section";

  const themeLabel = document.createElement("span");
  themeLabel.className = "settings-popup-label";
  themeLabel.textContent = "Theme";
  themeSection.appendChild(themeLabel);

  const themeRow = document.createElement("div");
  themeRow.className = "settings-popup-theme-row";

  const lightBtn = document.createElement("button");
  lightBtn.className = "settings-popup-theme-btn";
  lightBtn.textContent = "☀ Light";
  lightBtn.setAttribute("data-theme", "light");

  const darkBtn = document.createElement("button");
  darkBtn.className = "settings-popup-theme-btn";
  darkBtn.textContent = "🌙 Dark";
  darkBtn.setAttribute("data-theme", "dark");

  const updateThemeBtns = (t: "light" | "dark"): void => {
    lightBtn.classList.toggle("active", t === "light");
    darkBtn.classList.toggle("active", t === "dark");
  };
  updateThemeBtns(getCurrentTheme());

  lightBtn.addEventListener("click", () => {
    if (getCurrentTheme() !== "light") {
      toggleTheme();
      updateThemeBtns("light");
    }
  });
  darkBtn.addEventListener("click", () => {
    if (getCurrentTheme() !== "dark") {
      toggleTheme();
      updateThemeBtns("dark");
    }
  });

  themeRow.appendChild(lightBtn);
  themeRow.appendChild(darkBtn);
  themeSection.appendChild(themeRow);
  content.appendChild(themeSection);

  // ── Accent colour section ──────────────────────────────────────
  const colourSection = document.createElement("div");
  colourSection.className = "settings-popup-section";

  const colourLabel = document.createElement("span");
  colourLabel.className = "settings-popup-label";
  colourLabel.textContent = "Accent";
  colourSection.appendChild(colourLabel);

  const swatchRow = document.createElement("div");
  swatchRow.className = "settings-popup-swatch-row";

  const current = getCurrentColour();

  for (const preset of VALID_PRESETS) {
    const swatch = document.createElement("button");
    swatch.className = "colour-swatch";
    if (preset === current) swatch.classList.add("active");
    swatch.setAttribute("data-preset", preset);
    swatch.setAttribute("aria-label", PRESET_LABELS[preset]);
    swatch.setAttribute("title", PRESET_LABELS[preset]);

    if (preset === "rainbow") {
      swatch.style.background = "conic-gradient(red, yellow, lime, cyan, blue, magenta, red)";
    } else {
      swatch.style.background = PRESET_SWATCH[preset];
    }

    swatch.addEventListener("click", () => {
      setColour(preset);
      swatchRow.querySelectorAll(".colour-swatch").forEach((el) => {
        el.classList.toggle("active", el.getAttribute("data-preset") === preset);
      });
    });

    swatchRow.appendChild(swatch);
  }

  colourSection.appendChild(swatchRow);
  content.appendChild(colourSection);

  // ── Version ────────────────────────────────────────────────────────
  const versionSection = document.createElement("div");
  versionSection.className = "settings-popup-section settings-popup-version";

  const versionLabel = document.createElement("span");
  versionLabel.className = "settings-popup-label";
  versionLabel.textContent = "Version";
  versionSection.appendChild(versionLabel);

  const versionText = document.createElement("span");
  versionText.className = "settings-popup-version-text";
  versionText.textContent = `v${appVersion}`;
  if (gitCommit) {
    versionText.textContent += ` (${gitCommit})`;
  }
  versionSection.appendChild(versionText);
  content.appendChild(versionSection);

  // ── Admin link ─────────────────────────────────────────────────
  const adminSection = document.createElement("div");
  adminSection.className = "settings-popup-section";

  const adminLink = document.createElement("a");
  adminLink.className = "settings-popup-admin";
  adminLink.href = "/admin";
  adminLink.textContent = "⚙️ Admin";
  adminLink.addEventListener("click", closeSettingsPopup);

  adminSection.appendChild(adminLink);
  content.appendChild(adminSection);

  popup.appendChild(content);
  document.body.appendChild(popup);

  // Anchor directly beneath the gear button (fixed position, derived from
  // the button's current viewport rect, so it follows the re-parented gear).
  const rect = btn.getBoundingClientRect();
  popup.style.top = `${Math.round(rect.bottom + 8)}px`;
  popup.style.right = `${Math.max(8, Math.round(window.innerWidth - rect.right))}px`;
  btn.classList.add("active");
}

// Close on Escape
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    closeSettingsPopup();
  }
});

// Close on click outside
document.addEventListener("click", (e) => {
  if (!popup) return;
  const target = e.target as Node;
  if (popup.contains(target)) return;
  const btn = document.getElementById(SETTINGS_BTN_ID);
  if (btn && btn.contains(target)) return;
  closeSettingsPopup();
});

// Global keyboard shortcuts
window.addEventListener("keydown", (e) => {
  // Ctrl+E — navigate to encode page from anywhere
  if ((e.ctrlKey || e.metaKey) && e.key === "e") {
    // Don't intercept when user is typing in an input field
    const tag = (e.target as HTMLElement).tagName;
    if (tag === "INPUT" || tag === "TEXTAREA" || (e.target as HTMLElement).isContentEditable) {
      return;
    }
    e.preventDefault();
    // Only navigate if not already on the encode page
    const hash = window.location.hash.slice(1) || "/";
    if (hash !== "/encode") {
      navigate("/encode");
    }
    return;
  }
});
