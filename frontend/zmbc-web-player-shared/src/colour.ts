/**
 * Accent-colour management for the ZMBC web player.
 *
 * Lets users pick a highlight/accent colour from 5 presets:
 * gold (default), cyan, magenta, green, and rainbow auto-cycle.
 *
 * Resolution priority on first load:
 *   1. `localStorage.zmbc-colour` if set to a valid preset
 *   2. fallback to "gold"
 *
 * The selected preset sets `--accent` and `--accent-hover` CSS custom
 * properties on `document.documentElement`. The "rainbow" preset uses a
 * CSS animation (`@property --accent-hue` + `@keyframes accentRainbow`)
 * instead of a static hex value.
 *
 * Respects `prefers-reduced-motion` — rainbow animation is disabled
 * when the user has reduced-motion preferences.
 */

// ── Types ───────────────────────────────────────────────────────────────

export type AccentPreset = "gold" | "cyan" | "magenta" | "green" | "rainbow";

export const VALID_PRESETS: readonly AccentPreset[] = [
  "gold",
  "cyan",
  "magenta",
  "green",
  "rainbow",
] as const;

interface PresetDef {
  accent: string;
  accentHover: string;
}

// ── Preset definitions ──────────────────────────────────────────────────

const PRESETS: Record<Exclude<AccentPreset, "rainbow">, PresetDef> = {
  gold:    { accent: "#d4943a", accentHover: "#e0a84c" },
  cyan:    { accent: "#3aa8d4", accentHover: "#4cbce0" },
  magenta: { accent: "#d43a94", accentHover: "#e04ca8" },
  green:   { accent: "#3ad46a", accentHover: "#4ce07a" },
};

/** Preview swatch colours used for the picker UI buttons.
 *  Matches the preset accent values. */
export const PRESET_SWATCH: Record<AccentPreset, string> = {
  gold:    "#d4943a",
  cyan:    "#3aa8d4",
  magenta: "#d43a94",
  green:   "#3ad46a",
  // Rainbow gets a CSS gradient — this fallback is never rendered alone
  // but the key is needed for the Record type.
  rainbow: "conic-gradient(red, yellow, lime, cyan, blue, magenta, red)",
};

/** Human-readable label for each preset. */
export const PRESET_LABELS: Record<AccentPreset, string> = {
  gold:    "Gold",
  cyan:    "Cyan",
  magenta: "Magenta",
  green:   "Green",
  rainbow: "Rainbow",
};

// ── Constants ───────────────────────────────────────────────────────────

const STORAGE_KEY = "zmbc-colour";
const DEFAULT: AccentPreset = "gold";

// ── In-memory ───────────────────────────────────────────────────────────

let _current: AccentPreset | null = null;

// ── Helpers ─────────────────────────────────────────────────────────────

function isLocalStorageAvailable(): boolean {
  try { return typeof localStorage !== "undefined"; } catch { return false; }
}

function isDomAvailable(): boolean {
  try { return typeof document !== "undefined"; } catch { return false; }
}

// ── Public API ──────────────────────────────────────────────────────────

/** Returns the user's stored colour preference, or null if never set. */
export function getStoredColour(): AccentPreset | null {
  if (!isLocalStorageAvailable()) return null;
  try {
    const v = localStorage.getItem(STORAGE_KEY);
    const valid = new Set<string>(VALID_PRESETS);
    return valid.has(v ?? "") ? (v as AccentPreset) : null;
  } catch {
    return null;
  }
}

/** Returns the currently-selected accent preset. */
export function getCurrentColour(): AccentPreset {
  if (_current) return _current;
  _current = getStoredColour() ?? DEFAULT;
  return _current;
}

/** Apply the accent colour to :root CSS custom properties.
 *  Safe to call before DOMContentLoaded (no-ops). */
export function applyColour(p: AccentPreset): void {
  if (!isDomAvailable()) return;
  const root = document.documentElement;

  if (p === "rainbow") {
    // Let CSS handle the rainbow via the .colour-rainbow class.
    // Clear any static inline overrides so the class rule wins.
    root.style.removeProperty("--accent");
    root.style.removeProperty("--accent-hover");
    root.classList.add("colour-rainbow");
  } else {
    // Static preset — remove rainbow class, set inline hex values.
    root.classList.remove("colour-rainbow");
    root.style.setProperty("--accent", PRESETS[p].accent);
    root.style.setProperty("--accent-hover", PRESETS[p].accentHover);
  }

  _current = p;
}

/** Applies + persists an accent colour. Idempotent if same value. */
export function setColour(p: AccentPreset): void {
  applyColour(p);
  try { localStorage.setItem(STORAGE_KEY, p); } catch { /* private mode */ }
  notify(p);
}

/** Subscribe to colour changes. Returns an unsubscribe function. */
export function onColourChange(fn: (p: AccentPreset) => void): () => void {
  listeners.add(fn);
  return () => { listeners.delete(fn); };
}

const listeners = new Set<(p: AccentPreset) => void>();

function notify(p: AccentPreset): void {
  for (const fn of listeners) {
    try { fn(p); } catch { /* swallow listener errors */ }
  }
}

/** Initialise the accent colour from stored preference.
 *  Call once at startup. */
export function initColour(): AccentPreset {
  const p = getCurrentColour();
  applyColour(p);
  return p;
}
