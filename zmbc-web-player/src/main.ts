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
import { toggleTheme, getCurrentTheme, onThemeChange } from "zmbc-web-player-shared/theme";

const app = document.getElementById("app");
if (!app) {
  throw new Error("#app root element not found");
}

router.onRoute((path, query) => {
  app.innerHTML = "";
  if (path === "/watch") {
    const url = query.get("url");
    if (!url) {
      renderBrowse(app);
      return;
    }
    renderWatch(app, url);
  } else if (path === "/encode") {
    renderEncode(app).catch((e) => {
      app.innerHTML = `<div class="encode-page"><div class="encode-status error">Error: ${e.message}</div></div>`;
    });
  } else {
    renderBrowse(app);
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
