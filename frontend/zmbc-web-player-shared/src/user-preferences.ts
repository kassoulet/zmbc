/**
 * User preferences — localStorage-backed persistence for watch history
 * and browse page filter / sort preferences.
 *
 * All data is stored under a single `zmbc-preferences` JSON key in
 * localStorage.  This module provides synchronous reads (from a cached
 * in-memory copy) and async-safe writes that flush to localStorage on
 * every mutation.
 *
 * Schema versioning is handled via a `version` field — on load, if the
 * stored version doesn't match the current one, preferences are reset
 * to defaults.
 */
import type { DecoderFetchPolicy } from "./fetch-policy";
import { normalizeFetchPolicy } from "./fetch-policy";

// ── Constants ──────────────────────────────────────────────────────────

const STORAGE_KEY = "zmbc-preferences";
const CURRENT_VERSION = 1;

/** Maximum number of watched-video URLs to keep (LRU-evicted). */
const MAX_WATCH_HISTORY = 500;

// ── Types ──────────────────────────────────────────────────────────────

export interface BrowsePreferences {
  /** Last search query. */
  query: string;
  /** Active platform filters. */
  platforms: string[];
  /** Active type filters. */
  types: string[];
  /** Active group filters. */
  groups: string[];
  /** Active uploader filters. */
  uploaders: string[];
  /** Active release-party filters. */
  parties: string[];
  /** Active release-year filters. */
  years: string[];
  // Future: sortBy, sortOrder, etc.
}

const DEFAULT_BROWSE: BrowsePreferences = {
  query: "",
  platforms: [],
  types: [],
  groups: [],
  uploaders: [],
  parties: [],
  years: [],
};

/** Deep copy of browse preferences. The nested arrays must never be shared
 *  with the module-level `DEFAULT_BROWSE` (or with a caller's live state):
 *  browse.ts's filter handlers push into the arrays they read from
 *  `getBrowsePreferences()`, so a shallow `{ ...DEFAULT_BROWSE }` would
 *  permanently pollute the default on the first filter click and make
 *  `resetBrowsePreferences()` a no-op for the mutated categories. */
function cloneBrowse(b: BrowsePreferences): BrowsePreferences {
  return {
    ...b,
    platforms: [...b.platforms],
    types: [...b.types],
    groups: [...b.groups],
    uploaders: [...b.uploaders],
    parties: [...b.parties],
    years: [...b.years],
  };
}

export interface UserPreferences {
  version: number;
  /** Ordered array of video URLs the user has watched (most recent first). */
  watchHistory: string[];
  /** Browse page filter/sort preferences. */
  browse: BrowsePreferences;
  /** Player viewport scaling mode ("padding" | "two-pass"). Absent in older
   *  persisted data — falls back to the default. The retired "subpixel"
   *  value may still be on disk; see [`RETIRED_SCALING_MODES`]. */
  playerScaling?: string;
  /** Streaming fetch policy (GOP depth / request floor / cap) chosen by the
   *  user. Absent in older persisted data — falls back to the defaults.
   *  Stored normalized (all three fields present, in range). */
  fetchPolicy?: DecoderFetchPolicy;
  /** Pixel aspect handling: "auto" follows the header's PAR byte (320×200
   *  shown as 4:3), "square" shows stored pixels 1:1. Absent → "auto". */
  playerAspect?: string;
  /** CRT choice: "off", a CRT-tier preset id, or `deluxe:<preset id>`.
   *  Absent → "off". Validated by the caller against the live preset list. */
  playerCrt?: string;
  /** CRT Deluxe slider values, keyed by nothing — one set, reseeded from a
   *  preset when the user picks a different one. */
  playerCrtDeluxe?: { details: number; destruction: number; curvature: number };
}

// ── Player preferences ─────────────────────────────────────────────────

/** Valid viewport scaling modes (mirrors `SCALING_MODES` in shaders.ts;
 *  kept as a plain list to avoid a shader-module dependency here). */
const VALID_SCALING_MODES = ["padding", "two-pass", "smooth"];
const DEFAULT_SCALING_MODE = "two-pass";

/** Retired modes mapped onto their closest surviving equivalent.
 *
 *  `subpixel` ("Subpixel Grid AA") was removed once its fringe was corrected
 *  to be display-relative: it then differed from `two-pass` on ~2 % of pixels
 *  of realistic content, and it silently assumed horizontal RGB subpixel
 *  order, which the browser cannot verify (BGR panels invert the fringe).
 *
 *  It must be MAPPED, not just dropped from the valid list — the plain
 *  fallback is `DEFAULT_SCALING_MODE`, and when that default was `padding`
 *  (letterboxed), a `subpixel` user (a fill-the-viewport mode) would have
 *  been bounced to a jarring, unrelated mode. The default is now `two-pass`,
 *  so mapping and fallback coincide; the mapping stays as a guard. */
const RETIRED_SCALING_MODES: Record<string, string> = { subpixel: "two-pass" };

/** Get the persisted player scaling mode (always a valid mode). */
export function getPlayerScaling(): string {
  const v = ensurePrefs().playerScaling as string;
  const migrated = RETIRED_SCALING_MODES[v] ?? v;
  return VALID_SCALING_MODES.includes(migrated) ? migrated : DEFAULT_SCALING_MODE;
}

/** Persist the player scaling mode. Invalid values are ignored. */
export function savePlayerScaling(mode: string): void {
  if (!VALID_SCALING_MODES.includes(mode)) return;
  ensurePrefs().playerScaling = mode;
  saveToStorage();
}

/** Valid pixel-aspect modes. */
const VALID_ASPECT_MODES = ["auto", "square"];

/** Get the persisted pixel-aspect mode ("auto" | "square"). */
export function getPlayerAspect(): "auto" | "square" {
  const v = ensurePrefs().playerAspect;
  return v === "square" ? "square" : "auto";
}

/** Persist the pixel-aspect mode. Invalid values are ignored. */
export function savePlayerAspect(mode: string): void {
  if (!VALID_ASPECT_MODES.includes(mode)) return;
  ensurePrefs().playerAspect = mode;
  saveToStorage();
}

/** Get the persisted CRT choice ("off" when unset). The value is only
 *  shape-checked here; the player validates it against its preset lists
 *  (which live in the shader modules) and falls back to "off". */
export function getPlayerCrt(): string {
  const v = ensurePrefs().playerCrt;
  return typeof v === "string" && /^[a-z0-9:-]{1,40}$/.test(v) ? v : "off";
}

/** Persist the CRT choice. */
export function savePlayerCrt(value: string): void {
  if (!/^[a-z0-9:-]{1,40}$/.test(value)) return;
  ensurePrefs().playerCrt = value;
  saveToStorage();
}

/** Get the persisted CRT Deluxe sliders, or null when never adjusted. */
export function getPlayerCrtDeluxe(): { details: number; destruction: number; curvature: number } | null {
  const v = ensurePrefs().playerCrtDeluxe;
  if (!v || typeof v !== "object") return null;
  const ok = (n: unknown): n is number => typeof n === "number" && Number.isFinite(n) && n >= 0 && n <= 1;
  return ok(v.details) && ok(v.destruction) && ok(v.curvature)
    ? { details: v.details, destruction: v.destruction, curvature: v.curvature }
    : null;
}

/** Persist the CRT Deluxe sliders (each clamped to 0 … 1), or clear them. */
export function savePlayerCrtDeluxe(v: { details: number; destruction: number; curvature: number } | null): void {
  const c = (n: number) => (Number.isFinite(n) ? Math.min(1, Math.max(0, n)) : 0);
  if (v) {
    ensurePrefs().playerCrtDeluxe = { details: c(v.details), destruction: c(v.destruction), curvature: c(v.curvature) };
  } else {
    delete ensurePrefs().playerCrtDeluxe;
  }
  saveToStorage();
}

// ── Streaming fetch policy preference ──────────────────────────────────

/** Get the persisted streaming fetch policy (normalized; defaults when
 *  unset). Layered under URL params by `resolveFetchPolicy`. */
export function getFetchPolicy(): DecoderFetchPolicy {
  return ensurePrefs().fetchPolicy ?? {};
}

/** Persist the streaming fetch policy. Values are normalized (clamped into
 *  range, all fields present) before storage, so a stored policy always
 *  round-trips to a valid one. */
export function saveFetchPolicy(policy: DecoderFetchPolicy): void {
  ensurePrefs().fetchPolicy = normalizeFetchPolicy(policy);
  saveToStorage();
}

// ── In-memory cache ───────────────────────────────────────────────────

let _prefs: UserPreferences | null = null;

// ── Helpers ────────────────────────────────────────────────────────────

function isLocalStorageAvailable(): boolean {
  try {
    return typeof localStorage !== "undefined";
  } catch {
    return false;
  }
}

function loadFromStorage(): UserPreferences | null {
  if (!isLocalStorageAvailable()) return null;
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as UserPreferences;
    // Version check: reset if schema changed.
    if (parsed.version !== CURRENT_VERSION) return null;
    // Validate shape (defensive).
    if (!Array.isArray(parsed.watchHistory)) return null;
    if (!parsed.browse || typeof parsed.browse !== "object") return null;
    return parsed;
  } catch {
    return null;
  }
}

function saveToStorage(): void {
  if (!isLocalStorageAvailable() || !_prefs) return;
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(_prefs));
  } catch {
    // localStorage full or unavailable — silently ignore.
  }
}

function ensurePrefs(): UserPreferences {
  if (!_prefs) {
    _prefs = loadFromStorage() ?? {
      version: CURRENT_VERSION,
      watchHistory: [],
      browse: cloneBrowse(DEFAULT_BROWSE),
    };
  }
  return _prefs;
}

// ── Public API: watch history ──────────────────────────────────────────

/** Get the ordered list of watched video URLs (most recent first). */
export function getWatchHistory(): string[] {
  return ensurePrefs().watchHistory;
}

/** Check if a specific video URL has been watched. */
export function hasWatched(url: string): boolean {
  return ensurePrefs().watchHistory.includes(url);
}

/** Mark a video URL as watched (moves it to the front).
 *  LRU: if the history exceeds MAX_WATCH_HISTORY, the oldest entry
 *  is evicted. */
export function markWatched(url: string): void {
  const prefs = ensurePrefs();
  const idx = prefs.watchHistory.indexOf(url);
  if (idx === 0) return; // Already at the front.
  if (idx > 0) {
    prefs.watchHistory.splice(idx, 1);
  }
  prefs.watchHistory.unshift(url);
  // LRU eviction.
  if (prefs.watchHistory.length > MAX_WATCH_HISTORY) {
    prefs.watchHistory.length = MAX_WATCH_HISTORY;
  }
  saveToStorage();
}

/** Remove a URL from watch history. */
export function removeFromHistory(url: string): void {
  const prefs = ensurePrefs();
  const idx = prefs.watchHistory.indexOf(url);
  if (idx >= 0) {
    prefs.watchHistory.splice(idx, 1);
    saveToStorage();
  }
}

/** Clear the entire watch history. */
export function clearWatchHistory(): void {
  ensurePrefs().watchHistory = [];
  saveToStorage();
}

// ── Public API: browse preferences ─────────────────────────────────────

/** Get the persisted browse filter preferences. */
export function getBrowsePreferences(): BrowsePreferences {
  return ensurePrefs().browse;
}

/** Persist the current browse filter preferences. */
export function saveBrowsePreferences(prefs: BrowsePreferences): void {
  ensurePrefs().browse = { ...prefs };
  saveToStorage();
}

/** Reset browse preferences to defaults. */
export function resetBrowsePreferences(): void {
  ensurePrefs().browse = cloneBrowse(DEFAULT_BROWSE);
  saveToStorage();
}
