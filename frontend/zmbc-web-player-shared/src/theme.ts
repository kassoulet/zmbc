/**
 * Theme management for the ZMBC web players.
 *
 * Single source of truth for the active light/dark mode. Both web
 * packages import from here (§6.11 dedup pattern — no per-package
 * copies of this logic).
 *
 * Resolution priority on first load:
 *   1. `localStorage.zmbc-theme` if set (\"light\" or \"dark\")
 *   2. `window.matchMedia('(prefers-color-scheme: dark)')`
 *   3. fallback to \"dark\"
 *
 * After the user toggles once, the choice is persisted and overrides
 * the OS-level preference permanently. This is the standard convention;
 * an explicit \"auto\" mode that re-tracks the OS is not implemented
 * (deferred as overengineering for v1).
 *
 * FOUC prevention: the inline <script> in index.html runs this
 * resolution BEFORE the stylesheet is parsed, so the page never renders
 * in the wrong theme on first paint. (This only works because index.html
 * is a parsed document — scripts inserted via innerHTML never execute,
 * so views whose HTML is template-injected must call
 * `applyThemePreference` at startup instead.)
 */

export type Theme = "light" | "dark";

// Keep in sync with the inline FOUC <script> in index.html — the script
// can't import from this module (it runs before any modules load) so it
// hard-codes the same literal.
const STORAGE_KEY = "zmbc-theme";
const ATTR = "data-theme";

/** Returns \"dark\" if the OS reports prefers-color-scheme: dark, else \"light\".
 *  Falls back to \"dark\" when matchMedia is unavailable (very old browsers). */
export function getSystemPreference(): Theme {
  if (typeof window === "undefined" || !window.matchMedia) return "dark";
  return window.matchMedia("(prefers-color-scheme: dark)").matches
    ? "dark"
    : "light";
}

/** Returns the user's stored theme preference, or null if never set. */
export function getStoredTheme(): Theme | null {
  if (typeof localStorage === "undefined") return null;
  const v = localStorage.getItem(STORAGE_KEY);
  return v === "light" || v === "dark" ? v : null;
}

/** Returns the theme that should apply on first load, before any user toggle. */
export function resolveInitialTheme(): Theme {
  return getStoredTheme() ?? getSystemPreference();
}

/** Sets the data-theme attribute on <html>. Safe to call before DOMContentLoaded. */
export function applyTheme(t: Theme): void {
  if (typeof document === "undefined") return;
  document.documentElement.setAttribute(ATTR, t);
}

/** Reads the currently-applied theme from <html data-theme="...">.
 *  Falls back to resolveInitialTheme() (stored > system > dark) if the
 *  attribute is unset — e.g. when invoked before the FOUC inline script
 *  in index.html has had a chance to set it. */
export function getCurrentTheme(): Theme {
  if (typeof document === "undefined") return resolveInitialTheme();
  const v = document.documentElement.getAttribute(ATTR);
  return v === "light" || v === "dark" ? v : resolveInitialTheme();
}

/** Applies + persists a theme. Idempotent if same value. */
export function setTheme(t: Theme): void {
  applyTheme(t);
  try { localStorage.setItem(STORAGE_KEY, t); } catch { /* private mode */ }
}

/** Flips the theme; returns the new theme. */
export function toggleTheme(): Theme {
  const next: Theme = getCurrentTheme() === "dark" ? "light" : "dark";
  setTheme(next);
  notify(next);
  return next;
}

/** Subscribe to theme changes. Returns an unsubscribe function. */
export function onThemeChange(fn: (t: Theme) => void): () => void {
  listeners.add(fn);
  return () => { listeners.delete(fn); };
}

const listeners = new Set<(t: Theme) => void>();

/** Returns the toolbar-button icon for the OPPOSITE of the given theme
 *  (target-state convention: sun means "click to go to light"). */
export function getThemeIcon(t: Theme): string {
  return t === "dark" ? "☀" : "🌙";
}

function notify(t: Theme): void {
  for (const fn of listeners) {
    try { fn(t); } catch { /* swallow listener errors */ }
  }
}

/** Initialise the theme attribute from stored/system preference. Idempotent.
 *  Call once at startup if the FOUC inline <script> in index.html wasn't reached
 *  (e.g. when the player module loads after DOMContentLoaded). */
export function initTheme(): Theme {
  const t = resolveInitialTheme();
  applyTheme(t);
  return t;
}
