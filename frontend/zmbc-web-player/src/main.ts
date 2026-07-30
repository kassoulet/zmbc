/**
 * Entry point for the browse-and-watch web player.
 *
 * The app uses a tiny hash router. The default route renders the browse
 * grid from `manifest.json`; `#/watch?url=...` opens the player for a
 * single capture.
 */

import "./style.css";
import { router, navigate } from "./router";
import { renderBrowse } from "./browse";
import { renderWatch } from "./watch";
import { renderEncode } from "./encode";
import { renderStudio } from "./studio";
import { renderUpload } from "./upload";
import { Player } from "./simple-player";
import { renderStress } from "./stress";
import { renderAbout } from "./about";
import { toggleTheme, getCurrentTheme, onThemeChange } from "zmbc-web-player-shared/theme";
import { initColour, getCurrentColour, setColour, VALID_PRESETS, PRESET_LABELS, PRESET_SWATCH } from "zmbc-web-player-shared/colour";
import { isMockAuthEnabled, renderAuthButton } from "./auth";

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
      <label for="s-volume" class="volume-label" id="s-volume-label" title="Volume">🔊</label>
      <input type="range" id="s-volume" class="volume-slider" min="0" max="1" step="0.05" value="1" title="Volume">
      <label class="crt-label" for="sel-crt">CRT:</label>
      <select id="sel-crt">
        <option value="off">Off</option>
        <option value="scanline">Scanlines</option>
        <option value="shadow-mask">Shadow Mask</option>
        <option value="aperture-grille">Aperture Grille</option>
        <option value="phosphor-rgb">Phosphor RGB</option>
      </select>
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

/** Render the standalone simple-player view (playlist, drag-drop, PNG export). */
function renderSimplePlayer(): void {
  root.innerHTML = SIMPLE_PLAYER_HTML;
  root.className = "simple-player";
  // The Player constructor grabs DOM elements by ID from the template above.
  activeSimplePlayer = new Player();
}

/** Clean up the active simple-player instance before navigating away. */
function destroySimplePlayer(): void {
  if (activeSimplePlayer) {
    activeSimplePlayer.destroy();
    activeSimplePlayer = null;
  }
}

router.onRoute((path, query) => {
  destroySimplePlayer();
  // Call cleanup for any view that registered one (browse, studio, watch).
  if ((root as any).__browseCleanup) (root as any).__browseCleanup();
  if ((root as any).__uploadCleanup) (root as any).__uploadCleanup();
  if ((root as any).__studioCleanup) (root as any).__studioCleanup();
  if ((root as any).__watchCleanup) (root as any).__watchCleanup();
  if ((root as any).__aboutCleanup) (root as any).__aboutCleanup();
  root.innerHTML = "";
  root.className = "";
  if (path === "/watch") {
    const url = query.get("url");
    if (!url) {
      renderBrowse(root);
      return;
    }
    root.classList.add("watch");
    renderWatch(root, url);
  } else if (path === "/encode") {
    root.classList.add("encode-page");
    renderEncode(root).catch((e) => {
      root.innerHTML = `<div class="encode-page"><div class="encode-status error">Error: ${e.message}</div></div>`;
    });
  } else if (path === "/studio") {
    const url = query.get("url");
    if (!url) {
      renderBrowse(root);
      return;
    }
    root.classList.add("studio-page");
    renderStudio(root, url).catch((e) => {
      root.innerHTML = `<div class="studio-page"><div class="studio-status error">Error: ${e.message}</div></div>`;
    });
  } else if (path === "/upload") {
    root.classList.add("upload-page");
    renderUpload(root).catch((e) => {
      root.innerHTML = `<div class="upload-page"><div class="upload-status error">Error: ${e.message}</div></div>`;
    });
  } else if (path === "/stress") {
    root.classList.add("stress");
    renderStress(root).catch((e) => {
      root.innerHTML = `<div class="stress"><div class="stress-error">Error: ${e.message}</div></div>`;
    });
  } else if (path === "/about") {
    root.classList.add("about");
    renderAbout(root);
  } else if (path === "/player") {
    renderSimplePlayer();
  } else {
    root.classList.add("browse");
    renderBrowse(root);
  }
});

// Theme toggle (fixed top-right). Registered once on startup; persists across
// router innerHTML resets because the button lives outside #app in index.html.
const themeToggle = document.getElementById("theme-toggle");
if (themeToggle) {
  const updateIcon = (t: "light" | "dark") => {
    themeToggle.textContent = t === "dark" ? "☀" : "🌙";
  };
  updateIcon(getCurrentTheme());
  themeToggle.addEventListener("click", () => {
    toggleTheme();   // onThemeChange subscription below also fires
  });
  onThemeChange(updateIcon);
}

// ── Accent colour picker ────────────────────────────────────────────────

// Initialise accent colour from stored preference (or gold default).
initColour();

renderColourPicker();

/** Fixed-position colour preset picker, rendered outside #app so it
 *  survives route changes (same pattern as the theme toggle). */
function renderColourPicker(): void {
  const existing = document.getElementById("colour-picker");
  if (existing) existing.remove();

  const container = document.createElement("div");
  container.id = "colour-picker";
  container.className = "colour-picker";
  container.setAttribute("aria-label", "Accent colour");
  container.setAttribute("title", "Accent colour");

  const current = getCurrentColour();

  for (const preset of VALID_PRESETS) {
    const btn = document.createElement("button");
    btn.className = "colour-swatch";
    if (preset === current) btn.classList.add("active");
    btn.setAttribute("data-preset", preset);
    btn.setAttribute("aria-label", PRESET_LABELS[preset]);
    btn.setAttribute("title", PRESET_LABELS[preset]);

    if (preset === "rainbow") {
      // Render the rainbow swatch as a conic-gradient via inline style
      // (the CSS fallback handles non-supporting browsers).
      btn.style.background = "conic-gradient(red, yellow, lime, cyan, blue, magenta, red)";
    } else {
      btn.style.background = PRESET_SWATCH[preset];
    }

    btn.addEventListener("click", () => {
      setColour(preset);
      // Update active state on all swatches
      container.querySelectorAll(".colour-swatch").forEach((el) => {
        el.classList.toggle("active", el.getAttribute("data-preset") === preset);
      });
    });

    container.appendChild(btn);
  }

  document.body.appendChild(container);
}

// Auth button (sign-in / user dropdown) — rendered as a fixed-position
// element when mock auth is enabled (localhost or VITE_MOCK_AUTH=true).
if (isMockAuthEnabled()) {
  renderAuthOnRoute();
}

// Re-render auth button on route changes
function renderAuthOnRoute(): void {
  // Remove any existing auth button container
  const existing = document.getElementById("auth-header-root");
  if (existing) existing.remove();

  const headerRoot = document.createElement("div");
  headerRoot.id = "auth-header-root";
  headerRoot.className = "auth-header-root";
  document.body.appendChild(headerRoot);

  renderAuthButton(headerRoot);
}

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
