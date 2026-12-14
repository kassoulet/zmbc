/**
 * Watch view — single-capture player with basic transport controls.
 *
 * Details overlay: shows video metadata AND live performance stats
 * (decode time, FPS) in a single panel toggled by F1. The separate
 * "Stats for nerds" overlay has been absorbed into details.
 */

import { attachChromeIdle } from "./chrome-idle";
import { Decoder, HeaderInfo } from "zmbc-web-player-shared/decoder";
import { resolveFetchPolicy } from "zmbc-web-player-shared/fetch-policy";
import { Renderer } from "zmbc-web-player-shared/renderer";
import { DisplayControls, crtOptionsHtml, scaleOptionsHtml } from "zmbc-web-player-shared/display-controls";
import { installAudioTraceHook } from "zmbc-web-player-shared/audio";
import { installFetchTraceHook, traceFetch } from "zmbc-web-player-shared/fetch-trace";
import { installGopTraceHook, gopTraceStats } from "zmbc-web-player-shared/gop-trace";
import {
  installPaceTraceHook,
  isDisplayLimitedSkip,
  tracePace,
  tracePaceVsync,
  tracePaceReset,
  tracePaceSummary,
  paceTraceStats,
} from "zmbc-web-player-shared/pace-trace";
import { AudioTimeline, type AudioTimelineHost } from "zmbc-web-player-shared/audio-timeline";
import { DetailsOverlayController } from "zmbc-web-player-shared/details-overlay-controller";
import { gopAudioOffset, resyncFrame } from "zmbc-web-player-shared/audio-sync";
import { escapeHtml } from "zmbc-web-player-shared/dom";
import { PerfConsole, perfConsoleEnabled, type PerfSnapshot } from "zmbc-web-player-shared/perf-console";
import { pixelFormatLabel, audioLabel, compressionLabel } from "zmbc-web-player-shared/format-helpers";
import { navigate, routeHref } from "./router";
import { loadEntryById, loadManifest, type ManifestEntry } from "./manifest";
import { getGridCell, loadServerThumbgrid, type ThumbnailGrid } from "zmbc-web-player-shared/thumbnail-grid";
import { markWatched } from "zmbc-web-player-shared/user-preferences";
import { TIMEOUT_META_SIDECAR } from "zmbc-web-player-shared/timeouts";
import { apiBase } from "./media-base";
import { isCrtEnabled, isStudioEnabled } from "./features";
import { renderAuthButton } from "./auth";
import { traceWatch } from "./watch-trace";

/** How many decode-time samples to keep for the rolling FPS estimate. */
const TIMING_WINDOW = 120;

/** Accept the numeric/string forms used by sidecars and catalog JSON. */
function normalizePouetId(value: unknown): number {
  const id = typeof value === "number"
    ? value
    : typeof value === "string" && /^\d+$/.test(value)
      ? Number(value)
      : 0;
  return Number.isSafeInteger(id) && id > 0 ? id : 0;
}

/** Pull a 4-digit year from a release date ("1997-03-15" → "1997"). The
 *  separator anchor keeps day-first strings ("15-03-1997") from yielding a
 *  bogus "15" — release dates are written YYYY-MM-DD or as a bare year. */
function extractYear(value: unknown): string | null {
  if (typeof value !== "string" && typeof value !== "number") return null;
  const match = String(value).match(/^\s*(\d{4})(?:[-/. ]|$)/);
  return match ? match[1] : null;
}

/** Parse a time parameter like "1:30", "90s", "90", "1m30s" into seconds. */
function parseTimeParam(param: string): number {
  const s = param.trim().toLowerCase();
  if (!s) return 0;
  // MM:SS or H:MM:SS
  if (s.includes(":")) {
    const parts = s.split(":").map(Number);
    if (parts.length === 2) return parts[0] * 60 + parts[1];
    if (parts.length === 3) return parts[0] * 3600 + parts[1] * 60 + parts[2];
    return 0;
  }
  // 90s or 90
  if (s.endsWith("s")) return parseFloat(s.slice(0, -1)) || 0;
  // 1m30s
  if (s.includes("m")) {
    const [m, rest] = s.split("m");
    const mins = parseFloat(m) || 0;
    const secs = rest ? parseFloat(rest.replace("s", "")) || 0 : 0;
    return mins * 60 + secs;
  }
  // plain number = seconds
  return parseFloat(s) || 0;
}

/** Format seconds as a time parameter for URL (M:SS). */
function formatTimeParam(seconds: number): string {
  const m = Math.floor(seconds / 60);
  const s = Math.floor(seconds % 60);
  return `${m}:${String(s).padStart(2, "0")}`;
}

/** True for an AV1 Matroska rendition: the `.zmbc` watch UI cannot open one,
 *  the AV1 view can. Catalogued renditions keep their `.mkv` key. */
const MKV_URL = /\.mkv(?:[?#]|$)/i;

/** The catalog's container for a video (`catalog.media_type`, migration 0009). */
type MediaType = "zmbc" | "av1_mkv" | null | undefined;

/**
 * Which player a video needs.
 *
 * `media_type` decides, and the URL suffix only breaks the tie when there is
 * no type to read. That order is the whole point: a video's rendition can be
 * replaced with a different container under the same id (a `.zmbc`
 * recompressed to an AV1 `.mkv`), so the extension describes today's bytes but
 * is not the contract. A direct media URL — no catalog row — still has only
 * its suffix to go on, and a row that predates `media_type` answers null.
 */
function isAv1Rendition(url: string, mediaType: MediaType): boolean {
  if (mediaType === "av1_mkv") return true;
  if (mediaType === "zmbc") return false;
  return MKV_URL.test(url);
}

/** The catalog row for `url`, matched on the URL as the browser resolves it;
 *  a legacy relative entry compares as written. Null when nothing matches. */
async function catalogEntryFor(url: string): Promise<ManifestEntry | null> {
  const manifest = await loadManifest();
  const current = new URL(url, window.location.href).href;
  return (
    manifest.entries.find((candidate) => {
      try {
        return new URL(candidate.url, window.location.href).href === current;
      } catch {
        return candidate.url === url;
      }
    }) ?? null
  );
}

/** Mount the AV1 view in place of the `.zmbc` watch UI. */
async function renderAv1InWatch(
  container: HTMLElement,
  url: string,
  isCurrent: () => boolean,
): Promise<void> {
  const { renderAv1Player } = await import("./av1-player");
  if (!isCurrent()) return;
  const rawName = url.split("/").pop() || url;
  let name: string;
  try {
    name = decodeURIComponent(rawName);
  } catch {
    name = rawName;
  }
  renderAv1Player(container, url, { title: name, onBack: () => navigate("/") });
  // The catalog row carries the production title; the file name above is only
  // the placeholder until it answers. Best-effort, like the `.zmbc` header.
  try {
    const entry = await catalogEntryFor(url);
    const titleEl = document.getElementById("watch-title");
    if (isCurrent() && entry?.title && titleEl) {
      titleEl.textContent = entry.title;
      titleEl.title = `title: ${entry.title}`;
    }
  } catch {
    // No catalog: the file name stays.
  }
}

/** Resolve a short ID via the Worker API and render the watch page. */
async function resolveShortIdAndRender(container: HTMLElement, shortId: string, query?: URLSearchParams | null, isCurrent: () => boolean = () => true): Promise<void> {
  try {
    const api = apiBase();
    if (!api) throw new Error('Worker API not configured (ZMBC_API_BASE_URL)');

    const resp = await fetch(`${api}/api/resolve?v=${encodeURIComponent(shortId)}`, {
      signal: AbortSignal.timeout(5000),
    });
    if (!resp.ok) throw new Error(`Resolve failed (HTTP ${resp.status})`);
    const data = await resp.json();
    if (!data.url) throw new Error('No video URL returned');

    // The resolve endpoint should hand back a URL that points straight at the
    // video object, not an SPA path that the static host will rewrite into
    // index.html. Treat a doubled or wrong prefix as a backend problem.
    const normalizedUrl = data.url.replace(/([^:])\/+/g, "$1/").replace(/\/$/, "");
    if (!/^https?:\/\//i.test(normalizedUrl) && !/^\/?lowres-stream\//.test(normalizedUrl)) {
      throw new Error(`Resolve returned an unexpected URL shape: ${data.url}`);
    }

    // An AV1 rendition is not a `.zmbc`; mount the view that can play it.
    // The resolve answer carries the container, so the decision does not
    // depend on what the URL happens to end with.
    if (isAv1Rendition(normalizedUrl, data.media_type)) {
      await renderAv1InWatch(container, normalizedUrl, isCurrent);
      return;
    }

    // Now render with the resolved URL, preserving the t= param if present
    const timeOffsetSec = query?.get("t") ? parseTimeParam(query.get("t")!) : 0;
    // Pass the resolved URL and the original query (minus v=) to renderWatch logic
    // We'll call a modified render that takes the resolved URL directly
    const rawName = normalizedUrl.split("/").pop() || normalizedUrl;
    const resolvedUrl = normalizedUrl;
    let name: string;
    try {
      name = decodeURIComponent(rawName);
    } catch {
      name = rawName;
    }

    container.innerHTML = `
      <div class="watch" id="watch-app">
        <header class="watch-header">
          <button id="back" class="back-btn" aria-label="Back">←</button>
          <span class="logo-3d">lowres</span>
          <div class="watch-headline">
            <span class="watch-title" id="watch-title" title="title: ${escapeHtml(name)}">${escapeHtml(name)}</span>
          </div>
          <span class="watch-header-spacer" aria-hidden="true"></span>
          <span id="watch-subtitle" class="watch-subtitle" style="display:none"></span>
          <a id="watch-pouet" class="pouet-link-header" target="_blank" rel="noopener noreferrer" hidden title="Comment on this production on Pouët" aria-label="Comment on Pouët">💬</a>
          ${isStudioEnabled() ? `<a href="${routeHref(`/studio?url=${encodeURIComponent(normalizedUrl)}`)}" class="studio-btn-header requires-auth" title="Edit video metadata" aria-label="Edit video metadata">✏️</a>` : ""}
          <div id="watch-auth-btn"></div>
          <div id="settings-slot"></div>
        </header>
        <div class="viewport" id="viewport">
          <canvas id="canvas" tabindex="0" role="button" aria-label="Play video"></canvas>
          <div class="kbd-hints" id="kbd-hints">
            <span>Space: Play/Pause</span>
            <span>← →: Seek 5 s</span>
            <span>F: Fullscreen</span>
            <span>F1: Details</span>
          </div>
          <div id="error-popup" class="error-popup" hidden></div>
        </div>
        <div class="controls">
          <button id="play" class="control-btn" title="Play/Pause (Space)" aria-label="Play video">▶ Play</button>
          <div class="scrubber-wrapper" id="scrubber-wrapper">
            <input type="range" id="scrubber" min="0" max="0" value="0" class="scrubber">
            <div class="scrubber-preview" id="scrubber-preview" style="display:none">
              <div class="scrubber-preview-cell" id="scrubber-preview-cell">
                <div id="scrubber-preview-grid" class="scrubber-preview-grid"></div>
              </div>
              <span id="scrubber-preview-label" class="scrubber-preview-label">0:00</span>
            </div>
          </div>
          <span id="info" class="frame-info">0:00 / 0:00</span>
          <label for="volume" class="volume-label" id="volume-label" title="Volume">🔊</label>
          <input type="range" id="volume" class="volume-slider" min="0" max="1" step="0.05" value="1" title="Volume">
          <select id="scale" class="control-select" title="How the low-res frame is upscaled to the viewport (S)">
            ${scaleOptionsHtml()}
          </select>
          <button id="aspect" class="control-btn aspect-btn" hidden></button>
          ${isCrtEnabled() ? `<select id="crt" class="control-select" title="CRT emulation (C)">
            ${crtOptionsHtml()}
          </select>
          <button id="crt-settings" class="control-btn" title="CRT Deluxe settings" aria-label="CRT Deluxe settings" hidden>⚙</button>
          <div id="crt-panel" class="crt-panel" hidden></div>` : ""}
          <button id="fullscreen" class="control-btn" title="Toggle Fullscreen (F)" aria-label="Toggle Fullscreen">⛶</button>
        </div>
        <div class="watch-notes" id="watch-notes" hidden></div>
        <div class="watch-thumb-grid" id="watch-thumb-grid" style="display:none"
             title="Click a GOP cell to seek"></div>
        <div id="details-overlay" class="details-overlay" style="display:none"></div>
      </div>
    `;

    // Render auth button in header
    const authBtnContainer = document.getElementById("watch-auth-btn");
    if (authBtnContainer) {
      renderAuthButton(authBtnContainer);
    }

    document.getElementById("back")!.addEventListener("click", () => navigate("/"));

    // Clean up any previous WatchApp instance
    if ((container as any).__watchCleanup) {
      (container as any).__watchCleanup();
    }

    const canvas = document.getElementById("canvas") as HTMLCanvasElement;
    const renderer = new Renderer(canvas);
    const decodeWorker = new Worker(
      new URL("./decode-worker.ts", import.meta.url),
      { type: "module" },
    );
    // Session fetch policy: saved preference overlaid with URL params
    // (`?gops=4&floor=256k&cap=4m`) — lets power users trade bandwidth for
    // latency per-link.
    const decoder = new Decoder(decodeWorker, resolveFetchPolicy(query));
    const app = new WatchApp(decoder, renderer, normalizedUrl, container, true, query, timeOffsetSec);
    // Keep `data.url` around only as the raw backend response for any debug UI.
    app.rawResolveUrl = data.url;
    (container as any).__watchCleanup = () => app.destroy();
    app.init().catch((e) => showError(`Error: ${e.message}`));

  } catch (e: any) {
    container.innerHTML = `<div class="watch"><div class="studio-status error">Failed to resolve video: ${escapeHtml(e.message)}</div></div>`;
  }
}

/**
 * Open a video by its stable id (`#/watch?id=`).
 *
 * This is the link that survives a rendition replacement — the video keeps its
 * id while its object key (and container) can change — so the id is resolved
 * to whatever the catalog lists now, and the player is chosen from that row's
 * `media_type` rather than from the URL.
 */
async function resolveIdAndRender(
  container: HTMLElement,
  id: string,
  query?: URLSearchParams | null,
  isCurrent: () => boolean = () => true,
): Promise<void> {
  try {
    const entry = await loadEntryById(id);
    if (!isCurrent()) return;
    if (!entry) {
      container.innerHTML = `<div class="watch"><div class="studio-status error">Video not found: ${escapeHtml(id)}</div></div>`;
      return;
    }
    if (isAv1Rendition(entry.url, entry.mediaType as MediaType)) {
      await renderAv1InWatch(container, entry.url, isCurrent);
      return;
    }
    // Re-enter the `.zmbc` render with the resolved URL (the id is dropped so
    // this branch cannot run twice, `t=` is kept).
    renderWatch(container, entry.url, query ?? undefined, isCurrent);
  } catch (e: any) {
    container.innerHTML = `<div class="watch"><div class="studio-status error">Failed to resolve video: ${escapeHtml(e.message)}</div></div>`;
  }
}

/** A single metadata chip for the watch header's metadata line. When the
 *  field maps to a browse filter, `href` links the tag to the filtered
 *  browse view (e.g. a group name → `#/browse?group=Fairlight`) so a click
 *  on the group opens every other production from that group. Only the
 *  competition-result parts (rank, disqualified / n/a / not shown) carry
 *  no href. */
/** The Signal accent as an `rgba()` string for canvas drawing, which cannot
 *  resolve CSS variables. */
function accentRgba(alpha: number): string {
  const hex = getComputedStyle(document.documentElement).getPropertyValue("--signal-accent").trim();
  const m = /^#([0-9a-f]{6})$/i.exec(hex);
  if (!m) return `rgba(95, 139, 255, ${alpha})`;
  const v = parseInt(m[1], 16);
  return `rgba(${(v >> 16) & 255}, ${(v >> 8) & 255}, ${v & 255}, ${alpha})`;
}

export interface SubtitleTag {
  text: string;
  /** Browse URL carrying this tag's filter (#/browse?key=value). */
  href?: string;
  /** Hover-popup text: the field name prefixed to the value (e.g.
   *  "party: The Gathering") so a bare value pill is self-describing when
   *  inspected. Falls back to `text` when absent. */
  tooltip?: string;
}

/** Browse URL for one filter param — /?key=value. The filter keys
 *  match the browse URL scheme (q / platform / type / group / uploader /
 *  party / year). */
function browseFilterUrl(key: string, value: string): string {
  return `/?${new URLSearchParams({ [key]: value }).toString()}`;
}

/** Build the watch-page header metadata tags (groups · platforms · type ·
 *  party · year · rank · uploader) from the sidecar / catalog metadata. The
 *  uploader trails the production facts. Fields with a browse filter
 *  (uploader, groups, platforms, type, party, year) become links into the
 *  filtered browse view; competition-result parts (rank, status) stay
 *  plain text. Exported for unit tests. */
export function buildWatchSubtitleTags(meta: Record<string, unknown>): SubtitleTag[] {
  const tags: SubtitleTag[] = [];
  // Uploader attribution (stamped by the upload page or studio).
  // Pushed LAST so the uploader trails the production facts (groups ·
  // platforms · type · party · year · rank · uploader).
  const uploader = meta.uploader && typeof meta.uploader === "string" ? meta.uploader.trim() : "";
  // A production can be credited to several groups — the catalog/sidecar
  // carries a `groups` array; fall back to the legacy `group`. Each group
  // is its own tag so it links to the group's filtered browse view.
  const groups = Array.isArray(meta.groups)
    ? meta.groups.filter((g): g is string => typeof g === "string")
    : meta.group && typeof meta.group === "string"
      ? [meta.group]
      : [];
  for (const group of groups) {
    tags.push({ text: group, href: browseFilterUrl("group", group), tooltip: `group: ${group}` });
  }
  // A production can run on multiple platforms — the catalog/sidecar
  // carries a `platforms` array; fall back to the legacy `platform`.
  const platforms = Array.isArray(meta.platforms)
    ? meta.platforms.filter((p): p is string => typeof p === "string")
    : meta.platform && typeof meta.platform === "string"
      ? [meta.platform]
      : [];
  for (const platform of platforms) {
    tags.push({ text: platform, href: browseFilterUrl("platform", platform), tooltip: `platform: ${platform}` });
  }
  if (meta.type && typeof meta.type === "string") {
    tags.push({ text: meta.type, href: browseFilterUrl("type", meta.type), tooltip: `type: ${meta.type}` });
  }
  // Release context (Pouët): the party the production first showed at and
  // its release year — both link to the filtered browse view.
  if (meta.releaseParty && typeof meta.releaseParty === "string") {
    const party = meta.releaseParty.trim();
    if (party) {
      tags.push({ text: party, href: browseFilterUrl("party", party), tooltip: `party: ${party}` });
    }
  }
  const releaseYear = extractYear(meta.releaseDate);
  if (releaseYear) {
    tags.push({ text: releaseYear, href: browseFilterUrl("year", releaseYear), tooltip: `year: ${releaseYear}` });
  }
  // Competition result: a numeric rank, or a pouët result status when the
  // production did not place (codes 97 = disqualified, 98 = n/a, 99 = not
  // shown). The status wins — a disqualified prod must never read "rank #97".
  const rankStatus =
    typeof meta.rankStatus === "string" ? meta.rankStatus.trim() : "";
  if (
    rankStatus === "disqualified" ||
    rankStatus === "not shown" ||
    rankStatus === "n/a"
  ) {
    tags.push({ text: rankStatus, tooltip: `status: ${rankStatus}` });
  } else if (meta.ranked != null && /^\d+$/.test(String(meta.ranked))) {
    // Legacy sidecars stored the pouët result CODE in `ranked` (pouët's
    // real ranks are 1–96; 97/98/99 are the disqualified / n/a / not-shown
    // codes). Decode it so old data never reads "rank #97" either.
    const code = parseInt(String(meta.ranked), 10);
    if (code === 97) tags.push({ text: "disqualified", tooltip: "status: disqualified" });
    else if (code === 98) tags.push({ text: "n/a", tooltip: "status: n/a" });
    else if (code === 99) tags.push({ text: "not shown", tooltip: "status: not shown" });
    else tags.push({ text: `rank #${meta.ranked}`, tooltip: `rank: ${meta.ranked}` });
  }
  // Uploader last, trailing the production facts.
  if (uploader) {
    tags.push({
      text: `uploaded by ${uploader}`,
      href: browseFilterUrl("uploader", uploader),
      tooltip: `uploader: ${uploader}`,
    });
  }
  // Upload timestamp: when the `.zmbc` hit the bucket (S3 LastModified,
  // carried by the manifest as `uploadedAt`). A site fact, not a production
  // fact — it trails the uploader and links nowhere (browse has no upload-
  // date filter). Rendered YYYY-MM-DD with the full timestamp in the tooltip.
  const uploadedAt =
    meta.uploadedAt && typeof meta.uploadedAt === "string"
      ? meta.uploadedAt.trim()
      : "";
  if (uploadedAt) {
    const date = new Date(uploadedAt);
    const dateText = Number.isNaN(date.getTime())
      ? uploadedAt.slice(0, 10)
      : date.toISOString().slice(0, 10);
    tags.push({ text: `uploaded ${dateText}`, tooltip: `uploaded: ${uploadedAt}` });
  }
  return tags;
}

/** Back-compat: the metadata cluster as plain strings (each tag's text —
 *  groups and platforms are one string per item). Exported for unit tests;
 *  the live header renders tags via buildWatchSubtitleTags. */
export function buildWatchSubtitleParts(meta: Record<string, unknown>): string[] {
  return buildWatchSubtitleTags(meta).map((tag) => tag.text);
}

/** Bytes per second as MB/s — the unit a viewer compares with their link. */
function formatRate(bytesPerSec: number): string {
  if (!Number.isFinite(bytesPerSec) || bytesPerSec <= 0) return "unknown speed";
  return `${(bytesPerSec / (1024 * 1024)).toFixed(1)} MB/s`;
}

/** Fullscreen the WHOLE watch app (header + controls + video) instead of
 *  just the viewport, so the labels/controls are available in fullscreen —
 *  they float over the video and auto-hide on idle (see the `:fullscreen`
 *  chrome CSS + `.chrome-hidden`). */
/** Seconds one ←/→ press seeks. */
const SEEK_STEP_SECS = 5;

function toggleWatchFullscreen(): void {
  const target = document.getElementById("watch-app");
  if (document.fullscreenElement) {
    document.exitFullscreen();
  } else if (target) {
    target.requestFullscreen();
  }
}

export function renderWatch(container: HTMLElement, url: string, query?: URLSearchParams, isCurrent: () => boolean = () => true): void {
  // Handle short ID (v=XXXX) — resolve to full URL first
  const shortId = query?.get("v");
  if (shortId) {
    // Resolve short ID asynchronously, then render
    resolveShortIdAndRender(container, shortId, query, isCurrent);
    return;
  }

  // A stable video id: resolve the video's current rendition first, because
  // its container may have changed since the link was written.
  const stableId = query?.get("id");
  if (!url && stableId) {
    void resolveIdAndRender(container, stableId, query, isCurrent);
    return;
  }

  // A direct `.mkv` URL is an AV1 rendition, not a `.zmbc`. This is the one
  // case with no catalog row to read a `media_type` from.
  if (isAv1Rendition(url, null)) {
    void renderAv1InWatch(container, url, isCurrent);
    return;
  }

  // Parse time offset from URL (t=1:30 or t=90s or t=90)
  let timeOffsetSec = 0;
  if (query) {
    const tParam = query.get("t");
    if (tParam) timeOffsetSec = parseTimeParam(tParam);
  }
  const rawName = url.split("/").pop() || url;
  let name: string;
  try {
    name = decodeURIComponent(rawName);
  } catch {
    name = rawName;
  }

  const rawResolveUrl = null;

  container.innerHTML = `
    <div class="watch" id="watch-app">
      <header class="watch-header">
        <button id="back" class="back-btn" aria-label="Back">←</button>
        <span class="logo-3d">lowres</span>
        <div class="watch-headline">
          <span class="watch-title" id="watch-title" title="title: ${escapeHtml(name)}">${escapeHtml(name)}</span>
        </div>
        <span class="watch-header-spacer" aria-hidden="true"></span>
        <span id="watch-subtitle" class="watch-subtitle" style="display:none"></span>
        <!-- hidden until a real pouet.net href is assigned (no href="#" placeholder:
             an anchor without href is not clickable, so a bug can never scroll-to-top) -->
        <a id="watch-pouet" class="pouet-link-header" target="_blank" rel="noopener noreferrer" hidden title="Comment on this production on Pouët" aria-label="Comment on Pouët">💬</a>
        ${isStudioEnabled() ? `<a href="${routeHref(`/studio?url=${encodeURIComponent(url)}`)}" class="studio-btn-header requires-auth" title="Edit video metadata" aria-label="Edit video metadata">✏️</a>` : ""}
        ${rawResolveUrl ? `<button id="debug-resolve" class="debug-resolve" title="Raw resolve URL (dev)" aria-label="Raw resolve URL (dev)">⚙</button>` : ""}
        <div id="watch-auth-btn"></div>
        <div id="settings-slot"></div>
      </header>
      <div class="viewport" id="viewport">
        <canvas id="canvas" tabindex="0" role="button" aria-label="Play video"></canvas>
        <!-- Keyboard hints float over the video and fade out when the mouse
             goes idle (see the auto-hide logic in bindEvents). -->
        <div class="kbd-hints" id="kbd-hints">
          <span>Space: Play/Pause</span>
          <span>← →: Seek 5 s</span>
          <span>F: Fullscreen</span>
          <span>F1: Details</span>
        </div>
        <!-- Error popup: replaces the old status bar — only visible on failure. -->
        <div id="error-popup" class="error-popup" hidden></div>
      </div>
      <div class="controls">
        <button id="play" class="control-btn" title="Play/Pause (Space)" aria-label="Play video">▶ Play</button>
        <div class="scrubber-wrapper" id="scrubber-wrapper">
          <input type="range" id="scrubber" min="0" max="0" value="0" class="scrubber">
          <div class="scrubber-preview" id="scrubber-preview" style="display:none">
            <div class="scrubber-preview-cell" id="scrubber-preview-cell">
              <div id="scrubber-preview-grid" class="scrubber-preview-grid"></div>
            </div>
            <span id="scrubber-preview-label" class="scrubber-preview-label">0:00</span>
          </div>
        </div>
        <span id="info" class="frame-info">0:00 / 0:00</span>
        <label for="volume" class="volume-label" id="volume-label" title="Volume">🔊</label>
        <input type="range" id="volume" class="volume-slider" min="0" max="1" step="0.05" value="1" title="Volume">
        <!-- Scale method sits right before the CRT options (display-affect
             settings grouped together), then fullscreen at the far right. -->
        <select id="scale" class="control-select" title="How the low-res frame is upscaled to the viewport (S)">
          ${scaleOptionsHtml()}
        </select>
        <button id="aspect" class="control-btn aspect-btn" hidden></button>
        ${isCrtEnabled() ? `<select id="crt" class="control-select" title="CRT emulation (C)">
          ${crtOptionsHtml()}
        </select>
        <button id="crt-settings" class="control-btn" title="CRT Deluxe settings" aria-label="CRT Deluxe settings" hidden>⚙</button>
        <div id="crt-panel" class="crt-panel" hidden></div>` : ""}
        <button id="fullscreen" class="control-btn" title="Toggle Fullscreen (F)" aria-label="Toggle Fullscreen">⛶</button>
      </div>
      <div class="watch-notes" id="watch-notes" hidden></div>
      <div id="details-overlay" class="details-overlay" style="display:none"></div>
    </div>
  `;

  // Render auth button in header
  const authBtnContainer = document.getElementById("watch-auth-btn");
  if (authBtnContainer) {
    renderAuthButton(authBtnContainer);
  }

  document.getElementById("back")!.addEventListener("click", () => navigate("/"));

  // Clean up any previous WatchApp instance before creating a new one.
  // Uses the `__watchCleanup` callback (main.ts route handler calls it for
  // route-navigation cleanup; this handles same-route re-entry, e.g. user
  // clicks from one watch URL to another without going through the router).
  if ((container as any).__watchCleanup) {
    (container as any).__watchCleanup();
  }

  const canvas = document.getElementById("canvas") as HTMLCanvasElement;
  const renderer = new Renderer(canvas);
  const decodeWorker = new Worker(
    new URL("./decode-worker.ts", import.meta.url),
    { type: "module" },
  );
  // Session fetch policy: saved preference overlaid with URL params
  // (`?gops=4&floor=256k&cap=4m`) — lets power users trade bandwidth for
  // latency per-link.
  const decoder = new Decoder(decodeWorker, resolveFetchPolicy(query));
  const app = new WatchApp(decoder, renderer, url, container, true, query, timeOffsetSec);
  (container as any).__watchCleanup = () => app.destroy();
  app.init().catch((e) => showError(`Error: ${e.message}`));
}

class WatchApp {
  rawResolveUrl: string | null = null;
  private playing = false;
  private currentFrame = 0;
  private lastFrameTime = 0;
  /** Timestamp of the previous play-loop rAF callback (0 = none yet). */
  private _lastRafTs = 0;
  private animId = 0;
  private header: HeaderInfo | null = null;
  // ── Audio ──────────────────────────────────────────────────────────
  //
  // The Web Audio timeline, the pending-PCM queue, the startup gate and the
  // hidden-tab keep-alive live in the shared `AudioTimeline` — they were
  // duplicated byte-for-byte with simple-player.ts. Frame
  // rendering and its serialisation stay here: this view guards with
  // `_decodingFrame`, simple-player chains onto a promise, and merging those
  // silently would be a re-entrancy bug neither player had.
  private timeline!: AudioTimeline;
  /** Shorthand for the timeline's AudioPlayer (volume, overlay, pause/resume). */
  private get audio() {
    return this.timeline.audio;
  }
  /** Removes the `__zmbcAudioTrace()` console hook on destroy. */
  private _audioTraceCleanup: (() => void) | null = null;
  /** Removes the `__zmbcFetchTrace()` console hook on destroy. */
  private _fetchTraceCleanup: (() => void) | null = null;
  private _gopTraceCleanup: (() => void) | null = null;
  /** Removes the `__zmbcPaceTrace()` console hook on destroy. */
  private _paceTraceCleanup: (() => void) | null = null;

  /** Live view of this app for `AudioTimeline`. Getters, not values, so the
   *  timeline reads current state rather than a construction-time snapshot. */
  private _audioHost(): AudioTimelineHost {
    const view = this;
    return {
      get decoder() {
        return view.decoder;
      },
      get header() {
        return view.header;
      },
      get currentFrame() {
        return view.currentFrame;
      },
      get playing() {
        return view.playing;
      },
      resumePlayLoop: () => view.startPlayLoop(),
      // This view serialises frame rendering with `_decodingFrame`, the same
      // guard `loop()` uses; a far-target decode is not re-entrant with an
      // in-flight showFrame, so skip and retry on the next tick.
      requestFrame: (frame: number) => {
        if (view._decodingFrame) return;
        view.currentFrame = frame;
        view.showFrame(frame, true).catch((e) => showError(`Decode error: ${e.message}`));
      },
    };
  }
  /** Guards against concurrent `showFrame` calls during playback.
   *  Since `showFrame` awaits network + WASM decode, multiple
   *  `requestAnimationFrame` callbacks can fire during a single
   *  decode, causing a race on the Decoder's streaming state
   *  (`_cumulativeFrameCount`, `_currentBlockIndex`, `_frameQueue`).
   *  When set, `loop()` skips the frame and tries again next cycle. */
  private _decodingFrame = false;


  /** Server-generated thumbgrid (AVIF contact sheet, fixed 8-col
   *  geometry — no layout.json) for instant CSS-clipped scrubber
   *  previews. Loaded once per watch page — the scrubber never decodes
   *  video frames. */
  private _thumbGrid: ThumbnailGrid | null = null;

  /** Whether the decoder is backed by a Web Worker. */
  private hasWorker: boolean;
  private container: HTMLElement;

  /** Bound handler that re-shows the floating kbd-hints overlay (attached
   *  in `bindEvents`, detached in `destroy`). The idle timer it manages is
   *  cancelled via `_hintsIdleTimer`. */
  private _hintsShow: (() => void) | null = null;
  /** Cancels the kbd-hints idle timer (called from `destroy`). */
  private _hintsIdleTimer: (() => void) | null = null;
  /** Detaches the chrome idle-fade listeners (called from `destroy`). */
  private _chromeIdleDetach: (() => void) | null = null;

  /** Bound handlers so `destroy()` can detach the window/document listeners. */
  private readonly _onResize = (): void => this.renderer.resize();
  /** Fullscreen chrome lifecycle: entering fullscreen reveals the overlaid
   *  header + controls (and restarts the idle countdown); leaving fullscreen
   *  clears `.chrome-hidden` so the normal page layout is always visible. */
  private readonly _onFullscreenChange = (): void => {
    const app = document.getElementById("watch-app");
    app?.classList.remove("chrome-hidden");
    const hints = document.getElementById("kbd-hints");
    hints?.classList.remove("hidden");
    if (document.fullscreenElement && this._hintsShow) this._hintsShow();
  };
  /** Browsers may suspend Web Audio while a tab is backgrounded. Never pause
   * the player on blur/hidden; resume the context when the page is usable
   * again so losing window focus cannot become an implicit pause command. */
  private readonly _onWindowFocus = (): void => {
    this.timeline.stopBackground();
    if (this.playing) this.audio.resume();
  };
  /** Window blur is a softer signal than tab hide, but on some platforms
   * it still throttles rAF — keep the audio pipeline fed either way. */
  private readonly _onWindowBlur = (): void => {
    if (this.playing) this.timeline.startBackground();
  };
  private readonly _onVisibilityChange = (): void => {
    if (document.visibilityState === "visible") {
      this.timeline.stopBackground();
      if (this.playing) this.audio.resume();
    } else if (this.playing) {
      // Hidden tabs suspend requestAnimationFrame, so the play loop — and
      // with it the decoder's decode-ahead chain feeding scheduleGop —
      // stops. Without a keep-alive the Web Audio queue drains and the
      // audio goes silent until the tab is shown again.
      this.timeline.startBackground();
    }
  };
  private readonly _onKeydown = (e: KeyboardEvent): void => {
    switch (e.key) {
      case " ":
        e.preventDefault();
        this.togglePlay();
        break;
      case "ArrowLeft":
        // Seek back a fixed step. It used to jump a whole GOP, but a GOP is up
        // to 255 frames — seconds of footage, too coarse to be "back a bit".
        // Seeking keeps playing: the seek gate in seekTo() holds the frame
        // until the target GOP's audio lands (native-video behaviour).
        e.preventDefault();
        this.seekBy(-SEEK_STEP_SECS);
        break;
      case "ArrowRight":
        e.preventDefault();
        this.seekBy(SEEK_STEP_SECS);
        break;
      case "f":
      case "F":
        if (!e.ctrlKey) toggleWatchFullscreen();
        break;
      case "F1":
        e.preventDefault();
        this.overlay.toggle();
        break;
      default:
        if (this.display?.handleKey(e)) e.preventDefault();
    }
  };

  // ── Decode-performance tracking (live stats in details overlay) ───

  /** Rolling window of frame decode latencies (ms). */
  private _decodeTimes: number[] = [];
  /** Rolling window of renderer cost (ms): `texImage2D` upload + draw, as
   *  measured by `Renderer.timing`. Separate from decode because on a slow
   *  GPU (Raspberry Pi 4) the two fail independently — a file can decode
   *  comfortably inside the frame budget and still miss it on upload. */
  private _renderTimes: number[] = [];
  /** Rolling window of presentation latency (ms): from the start of the
   *  texture upload to the compositor tick that actually put the frame on
   *  screen. This is the only number here that includes GPU time; the
   *  WebGL calls themselves only queue work. */
  private _presentTimes: number[] = [];
  /** True while a presentation measurement is awaiting its rAF callback.
   *  One sample in flight is enough — queueing a callback per frame would
   *  make the instrumentation part of what it is measuring. */
  private _presentPending = false;
  /** Plot history: array of [gopCacheSize, bandwidthKBps, decodeMs, frameQueueLen].
   *  Kept for the performance plot canvas. Max ~300 samples (5 min @ 1 Hz).
   *  Bandwidth comes from `decoder.bandwidthEstimate` (accurate sliding-window
   *  measurement, not a cache-delta heuristic). `frameQueueLen` is collected
   *  but not currently plotted by `_drawPerfPlot` (only indices 0-2 are drawn) —
   *  retained for a future series rather than dropped, unlike the retired
   *  `nextQueueLen` slot this array used to also carry, which always read 0
   *  once the whole-GOP decode-ahead queue it measured was deleted. */
  private _plotHistory: number[][] = [];
  /** Timer handle for periodic performance plot redraw. */
  private _perfPlotTimer: ReturnType<typeof requestAnimationFrame> | null = null;
  /** Console profile + rolling performance summary. Independent of the F1
   *  overlay on purpose: on a slow device the overlay competes for the very
   *  budget it reports, and a console line can be pasted into a bug report. */
  private _perfConsole: PerfConsole;
  /** Scale / aspect / CRT controls; created in `bindEvents`. */
  private display: DisplayControls | null = null;

  constructor(
    private decoder: Decoder,
    private renderer: Renderer,
    private url: string,
    container: HTMLElement,
    hasWorker?: boolean,
    query?: URLSearchParams | null,
    private timeOffsetSec: number = 0,
  ) {
    const app = this;
    this.hasWorker = hasWorker ?? false;
    this._perfConsole = new PerfConsole(
      () => app._perfSnapshot(),
      perfConsoleEnabled(query),
    );
    this.container = container;
    this.timeline = new AudioTimeline(this._audioHost());
    this.overlay = new DetailsOverlayController({
      decoder: this.decoder,
      audio: this.timeline.audio,
      decodeTimes: this._decodeTimes,
      renderTimes: this._renderTimes,
      presentTimes: this._presentTimes,
      get platforms() {
        return app._sidecarMeta?.platforms ?? [];
      },
      get decoderLabel() {
        return app.hasWorker ? "Web Worker" : "Main thread";
      },
      get currentFrame() {
        return app.currentFrame;
      },
      // The watch page's perf plot is redrawn with the overlay.
      afterRender: () => app._drawPerfPlot(),
    });
    this._audioTraceCleanup = installAudioTraceHook(this.timeline.audio);
    this._fetchTraceCleanup = installFetchTraceHook();
    this._gopTraceCleanup = installGopTraceHook();
    this._paceTraceCleanup = installPaceTraceHook();
    this.decoder.setAudioReadyCallback(this.timeline.onAudioReady);
  }

  /** Details overlay visible? */
  /** F1 overlay — visibility + data plumbing live in the shared controller. */
  private overlay!: DetailsOverlayController;

  /** Metadata resolved from the .meta.json sidecar / catalog: the full
   *  platform list is shown as chips in the details overlay (the subtitle
   *  only joins them inline). Null until the sidecar loads. */
  private _sidecarMeta: { platforms: string[]; shortId?: string } | null = null;

  async init(): Promise<void> {
    // Kick off the metadata reads (sidecar + catalog manifest) IMMEDIATELY,
    // in parallel with WASM init and the video header stream below. The
    // header cluster (title / group / party / year / rank, Pouët link) is
    // small JSON — it must not queue behind the decoder's wasm download +
    // range-request, which can take seconds on slow connections. Both
    // methods are safe before the decoder is ready: the details overlay
    // early-returns without a header, and the thumbgrid falls back to the
    // manifest's gopCount when `this.header` is still null.
    this._loadSidecar();
    this._loadServerThumbgrid();
    await this.decoder.initWasm();
    this.header = await this.decoder.loadStreaming(this.url);
    // The first chunk is also the link measurement: if it arrived slower than
    // this file's average bitrate, streaming from here would stall on the
    // next GOP. Download the file once and play from the local copy instead.
    if (this.decoder.needsLocalDownload()) {
      await this._downloadLocally();
    }
    // Pin viewport to the header's max dimensions so multi-res files
    // don't cause the canvas to resize between GOPs of different sizes.
    this.renderer.setViewport(this.header.width, this.header.height);
    // Each GOP is shown at its own size and aspect (multi-resolution files).
    this.renderer.followFrameSize = true;
    const fc = this.decoder.frameCount;
    const scrubber = getEl<HTMLInputElement>("scrubber");
    scrubber.max = String(fc > 0 ? fc - 1 : 0);
    scrubber.value = "0";
    this.bindEvents();
    window.addEventListener("resize", this._onResize);
    await this.showFrame(0);
    this.renderer.resize();
    // Readiness signal for the e2e specs: the old status bar is gone, so
    // the watch container carries `data-state` instead ("streaming" when the
    // range-request decoder path was used, "loaded" for full-file mode).
    setWatchState(this.decoder.streaming ? "streaming" : "loaded");
    this.overlay.render();

    // Start periodic performance monitoring (cached scrubber, plot).
    this._startPerfMonitoring();

    // Console profile + rolling summary. Logged here because this is the
    // first point where the GPU strings, the canvas backing store and the
    // header are all known.
    this._logPerfProfile();

    // Mark this video as watched in user preferences.
    markWatched(this.url);

    // Apply time offset from URL (t=...)
    if (this.timeOffsetSec > 0 && this.header) {
      const targetFrame = Math.floor(this.timeOffsetSec * this.header.framerate_num / this.header.framerate_den);
      const maxFrame = this.decoder.frameCount - 1;
      const clampedFrame = Math.max(0, Math.min(maxFrame, targetFrame));
      if (clampedFrame > 0) {
        this.currentFrame = clampedFrame;
        this.seekTo(clampedFrame);
        // Update scrubber and time display
        this._scrubberEl().value = String(clampedFrame);
        const infoEl = this._infoEl();
        infoEl.dataset.frame = String(clampedFrame);
        const timecode = `${formatTimecode(clampedFrame, this.header)} / ${formatTimecode(this.decoder.frameCount - 1, this.header)}`;
        this._lastTimecode = timecode;
        infoEl.textContent = timecode;
      }
    }

    // Re-entry fallback for the thumbgrid only: if the early call (above)
    // ran before the header existed AND the manifest entry had no gopCount
    // (direct watch URLs, legacy manifests), the geometry was unknown and
    // the grid was skipped. Now that the decoder header is present, retry
    // once. No-op when the early call already loaded a grid.
    if (!this._thumbGrid) this._loadServerThumbgrid();
  }

  /**
   * The first chunk arrived slower than this file's average bitrate, so
   * range streaming would stall. Say so — with the measured rate, so the
   * number is auditable — then fetch the file once and play from the local
   * copy. There is no second mode switch after this: the rest of `init()`
   * runs against the full-file decoder.
   *
   * The wording stays neutral between fetching and reusing a stored copy: the
   * decoder decides that inside `loadFull()`, and the toast afterwards says
   * which one happened.
   */
  private async _downloadLocally(): Promise<void> {
    const popup = document.getElementById("error-popup");
    if (popup) {
      popup.classList.add("info");
      popup.textContent =
        `Your connection (${formatRate(this.decoder.initialDownloadBps)}) is too slow to stream this video ` +
        `(it needs about ${formatRate(this.decoder.streamRequiredBps)}). ` +
        `Preparing it for uninterrupted playback…`;
      popup.hidden = false;
    }
    setWatchState("downloading");
    try {
      this.header = await this.decoder.loadFull(this.url);
    } finally {
      if (popup) {
        popup.hidden = true;
        popup.classList.remove("info");
      }
    }
    if (this.decoder.loadedFromCache) {
      this.showToast("▶ Playing the copy downloaded earlier");
    }
  }

  /** Fetch the .meta.json sidecar and update the header with metadata. */
  private async _loadSidecar(): Promise<void> {
    try {
      // Derive .meta.json URL from the .zmbc URL when possible. Direct
      // watch URLs without the conventional suffix can still resolve their
      // Pouët metadata from the catalog.
      const metaUrl = this.url.replace(/\.zmbc(?:\?.*)?$/, ".meta.json");

      // Sidecars are the preferred source, but the catalog also carries
      // production metadata. Merge the matching manifest entry UNDERNEATH
      // the sidecar (sidecar fields win) so fields the sidecar does NOT
      // carry — most notably the `uploadedAt` timestamp and catalog-only
      // edits — still reach the header. Best-effort: a missing catalog
      // cannot hide the sidecar.
      let meta: Record<string, unknown> = {};
      try {
        if (metaUrl !== this.url) {
          const resp = await fetch(metaUrl, {
            signal: AbortSignal.timeout(TIMEOUT_META_SIDECAR),
          });
          traceFetch({ kind: "meta", url: metaUrl, status: resp.status });
          if (resp.ok) meta = await resp.json() as Record<string, unknown>;
        }
      } catch {
        // Continue with the catalog merge below.
      }
      try {
        const entry = await catalogEntryFor(this.url);
        if (entry) meta = { ...entry, ...meta };
      } catch {
        // Catalog fallback is best-effort; the player does not depend on it.
      }

      // Update header title
      const titleEl = document.getElementById("watch-title");
      if (titleEl && meta.title && typeof meta.title === "string") {
        titleEl.textContent = meta.title;
        // Hover popup carries the field name ("title: This Title").
        titleEl.title = `title: ${meta.title}`;
      }

      // Show a direct link to the matching Pouët production when the
      // catalog/sidecar carries its stable production ID.
      const pouetId = normalizePouetId(meta.pouet_id);
      const pouetLink = document.getElementById("watch-pouet") as HTMLAnchorElement | null;
      if (pouetLink && pouetId > 0) {
        pouetLink.href = `https://www.pouet.net/prod.php?which=${pouetId}`;
        pouetLink.hidden = false;
      }

      // Free-form notes published with the production (catalog-admin).
      // textContent, never innerHTML: this is operator-supplied prose.
      const notesEl = document.getElementById("watch-notes");
      if (notesEl && typeof meta.notes === "string" && meta.notes.trim()) {
        notesEl.textContent = meta.notes;
        notesEl.hidden = false;
      }

      // Show subtitle with group/platform description
      const subtitleEl = document.getElementById("watch-subtitle");
      if (!subtitleEl) return;

      const tags = buildWatchSubtitleTags(meta);

      // Keep the full platform list for the details overlay — the subtitle
      // joins them inline, the F1 overlay shows every platform as its own
      // chip. Rebuild the overlay so an open panel picks the platforms up
      // as soon as the sidecar arrives.
      const platforms = Array.isArray(meta.platforms)
        ? meta.platforms.filter((p): p is string => typeof p === "string")
        : meta.platform && typeof meta.platform === "string"
          ? [meta.platform]
          : [];
      this._sidecarMeta = { platforms, shortId: meta.short_id as string | undefined };
      this.overlay.render();

      if (tags.length > 0) {
        // Second line: one pill tag per metadata item. Tags for fields with
        // a browse filter (uploader, groups, platforms, type) are links into
        // the filtered browse view; context parts stay plain text.
        subtitleEl.textContent = "";
        for (const tag of tags) {
          const el = document.createElement(tag.href ? "a" : "span");
          el.className = tag.href ? "watch-tag watch-tag-link" : "watch-tag";
          if (tag.href) (el as HTMLAnchorElement).href = tag.href;
          el.textContent = tag.text;
          // Hover popup carries the field name (e.g. "party: The Gathering")
          // so a bare value pill is self-describing when inspected.
          el.title = tag.tooltip ?? tag.text;
          subtitleEl.appendChild(el);
        }
        subtitleEl.style.display = "flex";
      }
    } catch {
      // Sidecar not available — fine, header stays as filename
    }
  }

  private bindEvents(): void {
    const playBtn = getEl<HTMLButtonElement>("play");
    playBtn.addEventListener("click", () => this.togglePlay());
    // Treat the rendered video surface like a native video element: clicking
    // the canvas toggles playback without requiring the transport button.
    const videoSurface = getEl<HTMLCanvasElement>("canvas");
    videoSurface.addEventListener("click", () => this.togglePlay());
    videoSurface.addEventListener("keydown", (event) => {
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        event.stopPropagation();
        this.togglePlay();
      }
    });

    const scrubber = getEl<HTMLInputElement>("scrubber");
    scrubber.addEventListener("input", () => {
      // Scrub while playing keeps playing (native-video behaviour): seekTo()
      // opens the audio gate when playing, so the play loop holds the frame
      // until the target GOP's audio lands and then resumes advancing.
      this.seekTo(parseInt(scrubber.value, 10));
    });

    // Context menu on scrubber: "Copy URL at time"
    scrubber.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      if (!this.header) return;
      const fraction = parseFloat(scrubber.value) / (this.decoder.frameCount - 1 || 1);
      const seconds = fraction * (this.decoder.frameCount * this.header.framerate_den / this.header.framerate_num);
      const timeParam = formatTimeParam(seconds);
      const shortId = this._sidecarMeta?.shortId;
      const fullUrl = shortId
        ? `${window.location.origin}/watch?v=${shortId}&t=${encodeURIComponent(timeParam)}`
        : `${window.location.origin}/watch?url=${encodeURIComponent(this.url)}&t=${encodeURIComponent(timeParam)}`;
      navigator.clipboard.writeText(fullUrl).then(() => {
        this.showToast("📋 Copied shareable URL at time");
      });
    });

    // Scale / aspect / CRT controls (shared with the simple player):
    // persisted, keyboard S / A / C, each change redraws the current frame.
    this.display = new DisplayControls({
      renderer: this.renderer,
      scaleSelect: document.getElementById("scale") as HTMLSelectElement | null,
      crtSelect: document.getElementById("crt") as HTMLSelectElement | null,
      aspectButton: document.getElementById("aspect") as HTMLButtonElement | null,
      crtSettingsButton: document.getElementById("crt-settings") as HTMLButtonElement | null,
      crtPanel: document.getElementById("crt-panel"),
      crtEnabled: isCrtEnabled(),
      redraw: () => {
        this.showFrame(this.currentFrame).catch((e) => showError(`Decode error: ${e.message}`));
      },
      notify: (msg) => console.warn(msg),
    });
    // Pixel aspect from the header (PAR_4_3 → 320×200 shown as 4:3), unless
    // the user chose square pixels.
    if (this.header) {
      this.display.setVideo(this.header.width, this.header.height, this.header.display_aspect_ratio);
    }

    // Fullscreen toggle — enters fullscreen on the whole app so the header
    // + controls are available, floating over the video with auto-hide.
    getEl<HTMLButtonElement>("fullscreen").addEventListener("click", toggleWatchFullscreen);

    // Volume slider
    const volumeSlider = getEl<HTMLInputElement>("volume");
    const volumeLabel = getEl<HTMLElement>("volume-label");
    volumeSlider.addEventListener("input", () => {
      const v = parseFloat(volumeSlider.value);
      this.audio.volume = v;
      volumeLabel.textContent = v < 0.01 ? "🔇" : v < 0.4 ? "🔉" : "🔊";
    });

    // Scrubber preview — thumbnail clipped from the server thumbgrid
    const scrubberWrapper = document.getElementById("scrubber-wrapper");
    if (scrubberWrapper) {
      const preview = document.getElementById("scrubber-preview") as HTMLElement;
      const previewGrid = document.getElementById("scrubber-preview-grid") as HTMLElement;
      const previewLabel = document.getElementById("scrubber-preview-label") as HTMLElement;

      scrubberWrapper.addEventListener("mouseenter", () => {
        preview.style.display = "block";
      });

      scrubberWrapper.addEventListener("mousemove", (e) => {
        const rect = scrubberWrapper.getBoundingClientRect();
        const fraction = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
        const fc = this.decoder.frameCount;
        const frame = Math.round(fraction * (fc - 1));

        // Position the preview centred above the cursor.
        preview.style.left = `${fraction * 100}%`;
        previewLabel.textContent = this.header
          ? formatTimecode(frame, this.header)
          : `Frame ${frame + 1}`;

        // Grid path: instant CSS clip from the server AVIF sheet. No video
        // decode — if no thumbgrid is available (sidecar missing, still
        // loading, or failed) the preview shows the frame label only.
        const grid = this._thumbGrid;
        if (grid) {
          const cell = getGridCell(grid, frame);
          if (cell) {
            previewGrid.style.display = "block";
            // encodeURI matches browse.ts — a filename containing `"` or `)`
            // would otherwise break the CSS url() string.
            previewGrid.style.setProperty("background-image", `url("${encodeURI(grid.dataUrl)}")`);
            previewGrid.style.backgroundPosition = `-${cell.x}px -${cell.y}px`;
            previewGrid.style.backgroundSize = `${grid.cols * grid.cellW}px ${grid.rows * grid.cellH}px`;
            previewGrid.style.width = `${grid.cellW}px`;
            previewGrid.style.height = `${grid.cellH}px`;
            return;
          }
        }
        previewGrid.style.display = "none";
      });

      scrubberWrapper.addEventListener("mouseleave", () => {
        preview.style.display = "none";
      });
    }

    // Keyboard hints float over the video: visible while the mouse moves,
    // fade out after a short idle period. Also hidden by `.kbd-hints` when
    // the page is not focused (destroy re-shows on the next mousemove).
    // In fullscreen the same idle timer hides the overlaid header + controls
    // via `.chrome-hidden` on the app root (CSS scoped to `:fullscreen`).
    const hints = getEl<HTMLElement>("kbd-hints");
    const appRoot = getEl<HTMLElement>("watch-app");
    let hintsIdleTimer: ReturnType<typeof setTimeout> | null = null;
    const showHints = (): void => {
      hints.classList.remove("hidden");
      if (hintsIdleTimer !== null) clearTimeout(hintsIdleTimer);
      hintsIdleTimer = setTimeout(() => {
        hints.classList.add("hidden");
      }, 2500);
    };
    // The header + transport float over the video and fade while it plays.
    this._chromeIdleDetach = attachChromeIdle(appRoot, () => this.playing);
    showHints();
    document.addEventListener("mousemove", showHints);
    document.addEventListener("fullscreenchange", this._onFullscreenChange);
    this._hintsShow = showHints;
    this._hintsIdleTimer = () => {
      if (hintsIdleTimer !== null) clearTimeout(hintsIdleTimer);
    };
    document.addEventListener("keydown", this._onKeydown);
    window.addEventListener("focus", this._onWindowFocus);
    window.addEventListener("blur", this._onWindowBlur);
    document.addEventListener("visibilitychange", this._onVisibilityChange);
  }

  private togglePlay(): void {
    this.playing = !this.playing;
    this.updatePlayButton();
    if (this.playing) {
      // One watch per video per page load — the helper dedupes resuming
      // after a pause. Fired from the play path, not from init: loading a
      // page and leaving is not a watch.
      traceWatch(this.url);
      // Resume audio from wherever pause() suspended it (mid-GOP
      // pause/resume stays in sync with the frame). If this is the first
      // play after loading, schedule the active GOP immediately; later GOPs
      // arrive through the decoder's audio-ready callback.
      this.audio.resume();
      this.timeline.scheduleCurrent();
      this.timeline.drain();
      // The current GOP's audio may still be decoding (typical right after a
      // load or seek on large GOPs). If so, gate frame advancement until it
      // lands (loop() idles, the audio-ready callback releases via
      // tryStartPlayLoop(), and a timeout is the fallback for files whose
      // audio never arrives). Without the gate the video runs ahead of the
      // sound and the timeline anchor silently skips the beginning.
      this.timeline.openGate();
      this.startPlayLoop();
    } else {
      // Space / Play button is the PRIMARY pause path — suspend the
      // AudioContext here too, or the current GOP's audio keeps playing out.
      // Seeking (arrow keys / scrubber) does NOT pause: it re-opens the gate in seekTo() and keeps playing.
      this.timeline.stopBackground();
      this.audio.pause();
      this.timeline.releaseGate();
    }
  }


  /** Start (or restart) the play loop. Does NOT clear the audio gate — the
   *  loop idles while `timeline.waitingForAudio` is set, so callers must open
   *  the gate explicitly via `timeline.openGate()`. */
  private startPlayLoop(): void {
    this.lastFrameTime = performance.now();
    this._lastRafTs = 0;
    tracePaceReset(`${this.header?.width}x${this.header?.height}@${this._intervalMs().toFixed(1)}ms`);
    this._perfConsole.start();
    this.loop();
  }

  // ── Hidden-tab audio keep-alive ─────────────────────────────────────
  //
  // Browsers suspend requestAnimationFrame in hidden tabs, so the play
  // loop — and with it `showFrame` → `decoder.refreshPrefetch()` and the
  // whole decode-ahead chain — stops advancing. The Web Audio clock keeps
  // running, so the already-scheduled GOPs play out and then the queue
  // runs dry: silence until the tab is shown again. The keep-alive timer
  // advances the video position to wherever the audio clock already is
  // (AudioPlayer.mediaPosition), re-crossing GOP blocks through
  // decodeFrameAt — each crossing fires the audio-ready callback, which
  // schedules that GOP's PCM on the timeline — so audio keeps flowing in
  // the background and the picture is already at the right spot when the
  // user returns.







  private pause(): void {
    this.playing = false;
    // One final line at the pause boundary, then silence: a paused player
    // has nothing new to report and should not keep writing to the console.
    this._perfConsole.emit();
    this._perfConsole.stop();
    // Pacing verdict for the stretch just played, while the numbers still
    // refer to it — a summary printed only at teardown mixes every stretch.
    tracePaceSummary(true);
    this.updatePlayButton();
    this.timeline.stopBackground();
    // Suspend the AudioContext — otherwise the current GOP's audio keeps
    // playing out (up to a full GOP, ~10 s at the default 500-frame GOP)
    // after the video pauses.
    this.audio.pause();
    this.timeline.releaseGate();
  }

  private updatePlayButton(): void {
    const playBtn = getEl<HTMLButtonElement>("play");
    if (this.playing) {
      playBtn.textContent = "⏸ Pause";
      playBtn.setAttribute("aria-label", "Pause video");
      getEl<HTMLCanvasElement>("canvas").setAttribute("aria-label", "Pause video");
    } else {
      playBtn.textContent = "▶ Play";
      playBtn.setAttribute("aria-label", "Play video");
      getEl<HTMLCanvasElement>("canvas").setAttribute("aria-label", "Play video");
    }
  }

  /** One frame interval in ms, or 0 before the header is known. */
  private _intervalMs(): number {
    if (!this.header || this.header.framerate_num === 0) return 0;
    return (1000 * this.header.framerate_den) / this.header.framerate_num;
  }

  /** @param ts The rAF callback's vsync-aligned timestamp. The tick grid is
   *  taken from it rather than `performance.now()`: the latter jitters by a
   *  millisecond or two inside the callback, and when the display is slower
   *  than the video that jitter decides WHICH vsync skips a frame, turning an
   *  even 1-in-7 pattern into irregular double-skips. */
  private loop(ts?: number): void {
    if (!this.playing || !this.header) return;
    const stamp = ts ?? performance.now();
    if (this._lastRafTs > 0) tracePaceVsync(stamp - this._lastRafTs);
    this._lastRafTs = stamp;

    // Skip this frame if the previous decode is still in flight.
    // Without this guard, multiple `requestAnimationFrame` callbacks fire
    // during a single async `showFrame` (which awaits range-request + WASM
    // decode), causing concurrent mutations of the Decoder's streaming state.
    if (this._decodingFrame) {
      // Only a *late* tick is worth recording: rAF runs at the display rate,
      // which is routinely faster than the frame rate, so most blocked ticks
      // are simply the loop being asked before it was due.
      if (this._intervalMs() > 0 && performance.now() - this.lastFrameTime >= this._intervalMs()) {
        tracePace({ kind: "blocked", frame: this.currentFrame });
      }
      this.animId = requestAnimationFrame((t) => this.loop(t));
      return;
    }

    // While the audio gate is up (startup or a seek made while playing),
    // hold the CURRENT frame: advancing the video ahead of the sound would
    // make the timeline anchor skip the beginning of the new position. The
    // chain stays alive; the audio-ready callback (or the gate timeout)
    // calls startPlayLoop() to resume advancing.
    if (this.timeline.waitingForAudio) {
      this.animId = requestAnimationFrame((t) => this.loop(t));
      return;
    }

    const interval = this._intervalMs();
    const now = stamp;
    const elapsed = now - this.lastFrameTime;

    if (elapsed >= interval) {
      const max = this.decoder.frameCount;
      // A tick that arrives more than one interval late means the picture
      // stood still for the difference. Consume those missed intervals here
      // rather than discarding them: `lastFrameTime` re-bases below as if the
      // tick were on time, so a `+1` advance would leave the picture
      // permanently one frame behind real time for every late tick. The audio
      // clock keeps real time regardless, so that debt accumulated until
      // `resyncFrame` discharged it in one >=4-frame lurch (the threshold is
      // MAX_AV_DRIFT_FRAMES = 3, so a snap is never smaller than 4 frames).
      //
      // Catching up turns that into a 1-frame skip at the moment of lateness,
      // which is far less perceptible and stops the debt from building.
      //
      // Measured on the 384x272 50.12 fps capture, interleaved A/B under
      // identical load (same boundary and stall counts in both arms):
      // Firefox went from 3-4 snaps / 13-16 frames lurched per 25 s to zero,
      // and a LOADED Chromium from 9-15 snaps / 38-60 frames to zero. This is
      // not a Firefox bug — Firefox reaches the threshold on an idle machine
      // because its per-frame cost runs 2-3x Chromium's, and Chromium reaches
      // it too once the machine is busy.
      const missed = Math.floor(elapsed / interval) - 1;
      // Bounded by half the decoder's resident window: a larger jump would
      // land outside it and cost batch pulls, making the next tick later
      // still. Past that the deficit is a real stall (a long GOP open, a
      // hidden tab), which `resyncFrame` is the right instrument for.
      // Never skip past the final frame: the clamp keeps a catch-up from
      // ending playback early and dropping the last frames of the file.
      const framesLeft = Math.max(0, max - 1 - (this.currentFrame + 1));
      const catchUp = Math.min(missed, Decoder.WINDOW_FRAMES / 2, framesLeft);
      if (missed >= 1) {
        // A display slower than the video forces these skips; they are
        // expected, so they are counted as display drops, not late ticks.
        const byDisplay = isDisplayLimitedSkip(missed, interval);
        tracePace({
          kind: byDisplay ? "display" : "late",
          frame: this.currentFrame,
          lateMs: elapsed - interval,
          frames: missed,
          detail: catchUp < missed ? `caught up ${catchUp} (capped)` : `caught up ${catchUp}`,
        });
      }

      const wallTarget = this.currentFrame + 1 + catchUp;
      // Reconcile against the audio clock before advancing. Inert while A/V
      // agree within MAX_AV_DRIFT_FRAMES; past that the audio clock wins, so a
      // late GOP's epoch shift cannot become permanent drift. See resyncFrame.
      const target = resyncFrame({
        currentFrame: this.currentFrame,
        wallTarget,
        audioPosition: this.audio.mediaPosition,
        framerateNum: this.header.framerate_num,
        framerateDen: this.header.framerate_den,
      });
      if (target > wallTarget) {
        // The audio clock won and the picture is about to jump. Recorded
        // because this is the *visible* symptom of falling behind, and a jump
        // can land outside the decoder's resident window — costing batch
        // pulls that make the next tick later still.
        tracePace({
          kind: "resync",
          frame: this.currentFrame,
          toFrame: target,
          frames: target - wallTarget,
        });
      }
      if (target >= max) {
        this.pause();
        return;
      }
      this.currentFrame = target;
      this.lastFrameTime = now - (elapsed % interval);
      this.showFrame(this.currentFrame, true).catch((e) => showError(`Decode error: ${e.message}`));
    }

    this.animId = requestAnimationFrame((t) => this.loop(t));
  }

  /** Seek `secs` forward (negative = back), rounded to whole frames with the
   *  file's own framerate so a key press lands where the hints say it does. */
  private seekBy(secs: number): void {
    const num = this.header?.framerate_num ?? 0;
    const den = this.header?.framerate_den ?? 0;
    if (num <= 0 || den <= 0) return;
    this.seekTo(this.currentFrame + Math.round((secs * num) / den));
  }

  private seekTo(frame: number): void {
    const max = this.decoder.frameCount;
    frame = Math.max(0, Math.min(max > 0 ? max - 1 : 0, frame));
    if (frame === this.currentFrame) return;
    this.timeline.reset();
    this.currentFrame = frame;
    // A seek made while playing must not let the video run ahead of the
    // seek target's audio (same anchor-skip problem as startup).
    if (this.playing) this.timeline.openGate();
    this.showFrame(frame).catch((e) => showError(`Decode error: ${e.message}`));
  }



  /** Toggle the video details overlay. */

  /** Rebuild the details overlay content from current decoder state + live stats. */


  /** Start periodic performance monitoring: collect plot samples, draw
   *  cached scrubber regions, and redraw the performance plot canvas.
   *  Runs at 2 Hz via setInterval to keep overhead low. */
  private _startPerfMonitoring(): void {
    // Collect first sample immediately.
    this._collectPlotSample();

    // Schedule periodic sampling and redraws at 2 Hz.
    // Uses setInterval instead of requestAnimationFrame because these
    // operations require layout queries (getBoundingClientRect) and
    // canvas redraws that don't need to sync with the display refresh.
    this._perfPlotTimer = window.setInterval(() => {
      if (!this.header) return;
      this._collectPlotSample();
      this._drawCachedScrubber();
      this._drawPerfPlot();
    }, 500);
  }

  /** Collect a performance data sample and push to plot history.
   *  Bandwidth comes from `decoder.bandwidthEstimate` which tracks
   *  actual Range-request completed bytes over a 2-second sliding
   *  window — not a heuristic based on GOP cache delta. */
  private _collectPlotSample(): void {
    if (!this.decoder.streaming) return;

    const decodeMs = this._decodeTimes.length > 0
      ? this._decodeTimes[this._decodeTimes.length - 1]
      : 0;

    this._plotHistory.push([
      this.decoder.gopCacheSize,
      this.decoder.bandwidthEstimate / 1024, // KB/s
      decodeMs,
      this.decoder.frameQueueLength,
    ]);

    // Keep max ~300 samples (5 min @ 1 Hz, 2.5 min @ 2 Hz).
    if (this._plotHistory.length > 300) {
      this._plotHistory.shift();
    }
  }

  /** Draw cached GOP regions on the scrubber track as colored segments.
   *  Creates or reuses a background canvas element inside the scrubber wrapper.
   *  The canvas sits behind the native range input and gets drawn with
   *  accent-colored bars where GOP blocks are cached in the raw-buffer. */
  private _drawCachedScrubber(): void {
    if (!this.decoder.streaming || !this.header) return;

    const wrapper = document.getElementById("scrubber-wrapper");
    if (!wrapper) return;

    // Find or create the cache-overlay canvas.
    let overlay = wrapper.querySelector(".scrubber-cache-overlay") as HTMLCanvasElement | null;
    if (!overlay) {
      overlay = document.createElement("canvas");
      overlay.className = "scrubber-cache-overlay";
      overlay.style.position = "absolute";
      overlay.style.top = "50%";
      overlay.style.left = "0";
      overlay.style.right = "0";
      overlay.style.height = "4px";
      overlay.style.transform = "translateY(-50%)";
      overlay.style.pointerEvents = "none";
      overlay.style.zIndex = "1";
      overlay.style.borderRadius = "2px";
      wrapper.insertBefore(overlay, wrapper.firstChild);
    }

    const rect = wrapper.getBoundingClientRect();
    const w = Math.max(1, Math.round(rect.width));
    const h = 4;
    if (overlay.width !== w || overlay.height !== h) {
      overlay.width = w;
      overlay.height = h;
    }

    const ctx = overlay.getContext("2d");
    if (!ctx) return;

    // Clear.
    ctx.clearRect(0, 0, w, h);

    const ranges = this.decoder.cachedBlockRanges;
    if (ranges.length === 0) return;

    const totalBlocks = this.decoder.totalGopBlocks;
    if (totalBlocks <= 0) return;

    // Draw a thin accent bar for each cached GOP block.
    ctx.fillStyle = accentRgba(0.6);
    for (const r of ranges) {
      const x = (r.blockIndex / totalBlocks) * w;
      const bw = Math.max(2, w / totalBlocks);
      ctx.fillRect(Math.round(x), 0, Math.round(bw), h);
    }

    // Highlight the currently-active GOP block.
    const curBlock = this.decoder.currentGopBlock;
    ctx.fillStyle = accentRgba(0.9);
    const cx = (curBlock / totalBlocks) * w;
    const cbw2 = Math.max(2, w / totalBlocks);
    ctx.fillRect(Math.round(cx), 0, Math.round(cbw2), h);
  }

  /** Draw the performance plot on the perf-plot canvas in the details overlay.
   *  Shows three metrics over time: GOP cache size (green area), bandwidth
   *  (blue line), and decode time (orange line). */
  private _drawPerfPlot(): void {
    const canvas = document.getElementById("perf-plot-canvas") as HTMLCanvasElement | null;
    if (!canvas) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const w = canvas.width;
    const h = canvas.height;
    const data = this._plotHistory;
    if (data.length < 2) {
      ctx.clearRect(0, 0, w, h);
      ctx.fillStyle = "rgba(255,255,255,0.15)";
      ctx.font = "10px monospace";
      ctx.textAlign = "center";
      ctx.fillText("Collecting data\u2026", w / 2, h / 2 + 3);
      return;
    }

    ctx.clearRect(0, 0, w, h);

    // Compute max values for normalization.
    let maxCache = 0;
    let maxBW = 0;
    let maxDecode = 0;
    for (const s of data) {
      if (s[0] > maxCache) maxCache = s[0];
      if (s[1] > maxBW) maxBW = s[1];
      if (s[2] > maxDecode) maxDecode = s[2];
    }
    if (maxCache === 0) maxCache = 1;
    if (maxBW === 0) maxBW = 1;
    if (maxDecode === 0) maxDecode = 1;

    // Plot area with margins for labels
    const marginLeft = 36;
    const marginRight = 4;
    const marginTop = 20;
    const marginBottom = 16;
    const plotW = w - marginLeft - marginRight;
    const plotH = h - marginTop - marginBottom;

    // Draw background grid
    ctx.strokeStyle = "rgba(255,255,255,0.05)";
    ctx.lineWidth = 1;
    // Horizontal grid lines (4)
    for (let i = 0; i <= 4; i++) {
      const y = marginTop + (i / 4) * plotH;
      ctx.beginPath();
      ctx.moveTo(marginLeft, y);
      ctx.lineTo(marginLeft + plotW, y);
      ctx.stroke();
    }
    // Vertical grid lines (5)
    for (let i = 0; i <= 5; i++) {
      const x = marginLeft + (i / 5) * plotW;
      ctx.beginPath();
      ctx.moveTo(x, marginTop);
      ctx.lineTo(x, marginTop + plotH);
      ctx.stroke();
    }

    // \u2500\u2500 Cache size (green area) \u2500\u2500
    ctx.beginPath();
    ctx.moveTo(marginLeft, marginTop + plotH);
    for (let i = 0; i < data.length; i++) {
      const x = marginLeft + (i / (data.length - 1)) * plotW;
      const y = marginTop + plotH - (data[i][0] / maxCache) * plotH;
      ctx.lineTo(x, y);
    }
    ctx.lineTo(marginLeft + plotW, marginTop + plotH);
    ctx.closePath();
    ctx.fillStyle = "rgba(68, 170, 102, 0.15)";
    ctx.fill();

    // \u2500\u2500 Bandwidth (blue line) \u2500\u2500
    ctx.beginPath();
    for (let i = 0; i < data.length; i++) {
      const x = marginLeft + (i / (data.length - 1)) * plotW;
      const y = marginTop + plotH - (data[i][1] / maxBW) * plotH;
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    }
    ctx.strokeStyle = "rgba(110, 190, 240, 0.9)";
    ctx.lineWidth = 1.5;
    ctx.stroke();

    // \u2500\u2500 Decode time (orange line) \u2500\u2500
    ctx.beginPath();
    for (let i = 0; i < data.length; i++) {
      const x = marginLeft + (i / (data.length - 1)) * plotW;
      const y = marginTop + plotH - (data[i][2] / maxDecode) * plotH;
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    }
    ctx.strokeStyle = accentRgba(0.9);
    ctx.lineWidth = 1.5;
    ctx.stroke();

    // \u2500\u2500 Legend \u2500\u2500
    const legendY = marginTop + 4;
    ctx.font = "8px monospace";
    ctx.textAlign = "left";
    // Cache (green square)
    ctx.fillStyle = "rgba(68, 170, 102, 0.5)";
    ctx.fillRect(marginLeft + 2, legendY, 8, 8);
    ctx.fillStyle = "rgba(255,255,255,0.7)";
    ctx.fillText("Cache (GOPs)", marginLeft + 14, legendY + 6);
    // Bandwidth (blue line)
    ctx.strokeStyle = "rgba(110, 190, 240, 0.9)";
    ctx.lineWidth = 2;
    ctx.beginPath();
    ctx.moveTo(marginLeft + 90, legendY + 4);
    ctx.lineTo(marginLeft + 110, legendY + 4);
    ctx.stroke();
    ctx.fillStyle = "rgba(255,255,255,0.7)";
    ctx.fillText("BW (KB/s)", marginLeft + 114, legendY + 6);
    // Decode (orange line)
    ctx.strokeStyle = accentRgba(0.9);
    ctx.beginPath();
    ctx.moveTo(marginLeft + 185, legendY + 4);
    ctx.lineTo(marginLeft + 205, legendY + 4);
    ctx.stroke();
    ctx.fillStyle = "rgba(255,255,255,0.7)";
    ctx.fillText("Decode (ms)", marginLeft + 209, legendY + 6);

    // \u2500\u2500 Y-axis labels (right side, for each metric) \u2500\u2500
    ctx.fillStyle = "rgba(255,255,255,0.5)";
    ctx.font = "7px monospace";
    ctx.textAlign = "right";
    // Cache max
    ctx.fillStyle = "rgba(68, 170, 102, 0.8)";
    ctx.fillText(`${maxCache}`, marginLeft - 2, marginTop + 8);
    // Bandwidth max
    ctx.fillStyle = "rgba(110, 190, 240, 0.8)";
    ctx.fillText(`${maxBW.toFixed(0)}K`, marginLeft - 2, marginTop + plotH * 0.5 + 3);
    // Decode max
    ctx.fillStyle = accentRgba(0.8);
    ctx.fillText(`${maxDecode.toFixed(0)}ms`, marginLeft - 2, marginTop + plotH - 2);

    // \u2500\u2500 Current values (latest sample) \u2500\u2500
    const latest = data[data.length - 1];
    ctx.font = "7px monospace";
    ctx.textAlign = "left";
    ctx.fillStyle = "rgba(68, 170, 102, 0.9)";
    ctx.fillText(`Cache: ${latest[0]}`, marginLeft + 2, marginTop + plotH + 12);
    ctx.fillStyle = "rgba(110, 190, 240, 0.9)";
    ctx.fillText(`BW: ${latest[1].toFixed(0)} KB/s`, marginLeft + 90, marginTop + plotH + 12);
    ctx.fillStyle = accentRgba(0.9);
    ctx.fillText(`Decode: ${latest[2].toFixed(1)} ms`, marginLeft + 190, marginTop + plotH + 12);

    // \u2500\u2500 Time axis label \u2500\u2500
    ctx.fillStyle = "rgba(255,255,255,0.4)";
    ctx.font = "7px monospace";
    ctx.textAlign = "center";
    const intervalSec = 0.5; // 2 Hz sampling
    const totalSec = (data.length - 1) * intervalSec;
    ctx.fillText(`${totalSec.toFixed(0)}s`, marginLeft + plotW / 2, h - 2);
    ctx.textAlign = "left";
    ctx.fillText("now", marginLeft + plotW - 10, h - 2);
    ctx.textAlign = "right";
    ctx.fillText(`${totalSec.toFixed(0)}s ago`, marginLeft - 2, h - 2);
  }

  /** Load the pre-built server thumbgrid (AVIF contact sheet, fixed 8-col
   *  geometry — no layout.json) for instant scrubber previews.
   *
   *  The grid is generated server-side (encoder / `zmbc-inspect thumbgrid`,
   *  mirrored by the catalog writer) and served next to the `.zmbc` as
   *  `<stem>-thumbgrid.avif`: one 160×120 cell per GOP, 8 columns, every
   *  GOP rendered. An AV1 `.mkv` rendition carries the same sheet beside it.
   *  The scrubber clips cells from this sheet with pure CSS — it never
   *  decodes video frames. Prefer the catalog manifest's `thumbnail` URL
   *  (the exact served location); fall back to the `<stem>-thumbgrid.avif`
   *  convention for direct watch URLs that don't match a manifest entry.
   *  The cell count = the source's GOP count (manifest `gopCount` or the
   *  loaded decoder's header).
   */
  private async _loadServerThumbgrid(): Promise<void> {
    let thumbUrl: string | null = null;
    let gopCount: number | undefined;
    let frameCount: number | undefined;
    try {
      const manifest = await loadManifest();
      const current = new URL(this.url, window.location.href).href;
      const entry = manifest.entries.find((candidate) => {
        try {
          return new URL(candidate.url, window.location.href).href === current;
        } catch {
          return candidate.url === this.url;
        }
      });
      if (entry?.thumbnail) thumbUrl = entry.thumbnail;
      if (entry) {
        gopCount = entry.gopCount;
        frameCount = entry.frameCount;
      }
    } catch {
      // Manifest unreachable — fall through to the convention URL.
    }
    if (!thumbUrl) {
      // Same convention for a `.mkv` rendition: its AVIF grid sits beside it.
      const derived = this.url.replace(/\.(?:zmbc|mkv)(?:[?#].*)?$/, "-thumbgrid.avif");
      if (derived !== this.url) thumbUrl = derived;
    }
    if (!thumbUrl) return;

    try {
      const grid = await loadServerThumbgrid(thumbUrl, {
        // Grid cell count = the source's GOP count. Prefer the catalog
        // entry; fall back to the loaded decoder's header for direct-URL
        // watch pages.
        gopCount: gopCount ?? this.header?.gop_count,
        frameCount: frameCount ?? this.decoder.frameCount,
      });
      this._thumbGrid = grid;
      if (grid) {
        setWatchState(this.decoder.streaming ? "streaming" : "loaded");
      }
    } catch {
      // No grid — the scrubber shows the frame label only.
    }
  }

  /** Clean up the WatchApp — cancel animation and release audio. */
  destroy(): void {
    this.playing = false;
    this.timeline.clearPending();
    this.timeline.releaseGate();
    cancelAnimationFrame(this.animId);
    this.timeline.stopBackground();
    // Detach the window/document listeners FIRST so no handler can fire
    // mid-teardown while the renderer and decoder are being disposed.
    window.removeEventListener("resize", this._onResize);
    window.removeEventListener("focus", this._onWindowFocus);
    window.removeEventListener("blur", this._onWindowBlur);
    document.removeEventListener("visibilitychange", this._onVisibilityChange);
    document.removeEventListener("keydown", this._onKeydown);
    document.removeEventListener("fullscreenchange", this._onFullscreenChange);
    this.display?.destroy();
    this.display = null;
    if (this._hintsShow) document.removeEventListener("mousemove", this._hintsShow);
    if (this._hintsIdleTimer) this._hintsIdleTimer();
    this._chromeIdleDetach?.();
    if (this._perfPlotTimer !== null) {
      clearInterval(this._perfPlotTimer);
      this._perfPlotTimer = null;
    }
    this._perfConsole.stop();
    this.timeline.clearPending();
    if (this._audioTraceCleanup) {
      this._audioTraceCleanup();
      this._audioTraceCleanup = null;
    }
    if (this._fetchTraceCleanup) {
      this._fetchTraceCleanup();
      this._fetchTraceCleanup = null;
    }
    if (this._gopTraceCleanup) {
      this._gopTraceCleanup();
      this._gopTraceCleanup = null;
    }
    if (this._paceTraceCleanup) {
      this._paceTraceCleanup();
      this._paceTraceCleanup = null;
    }
    this.audio.close();
    // Release the WebGL context — wasm-bindgen objects aren't the only
    // thing that isn't GC'd: browsers cap live WebGL contexts and force-lose
    // the oldest past the limit, so every watch visit that skips this leaks
    // a context and its GPU memory.
    this.renderer.dispose();
    this._thumbGrid = null;
    // Free the WASM decoder (and its decode worker) — wasm-bindgen objects
    // aren't GC'd by JS, so without this every watch visit leaks the
    // decoder's full-file buffer clone and decode state.
    this.decoder.free();
  }

  /** Show a temporary toast notification. */
  private showToast(message: string): void {
    const toast = document.createElement("div");
    toast.className = "toast";
    toast.textContent = message;
    toast.style.cssText = "position:fixed;bottom:24px;left:50%;transform:translateX(-50%);background:rgba(0,0,0,0.85);color:#fff;padding:8px 16px;border-radius:6px;font-size:13px;z-index:10000;opacity:0;transition:opacity .15s";
    document.body.appendChild(toast);
    requestAnimationFrame(() => { toast.style.opacity = "1"; });
    setTimeout(() => {
      toast.style.opacity = "0";
      setTimeout(() => toast.remove(), 200);
    }, 2000);
  }

  /** The scrubber input, looked up once. `getElementById` per frame is small
   *  but it is on the hot path and the element does not change for the life
   *  of the view. Lazy rather than constructor-time: the view is constructed
   *  before its template is in the document. */
  private _scrubberCache: HTMLInputElement | null = null;
  private _scrubberEl(): HTMLInputElement {
    return (this._scrubberCache ??= getEl<HTMLInputElement>("scrubber"));
  }

  /** The timecode readout, cached for the same reason as the scrubber. */
  private _infoCache: HTMLSpanElement | null = null;
  private _infoEl(): HTMLSpanElement {
    return (this._infoCache ??= getEl<HTMLSpanElement>("info"));
  }

  /** Last timecode string written, so an unchanged one is not rewritten. */
  private _lastTimecode = "";

  /** Current numbers for one console summary line, or null when there is
   *  nothing meaningful yet (no header, or not a single frame decoded). */
  private _perfSnapshot(): PerfSnapshot | null {
    if (!this.header || this._decodeTimes.length === 0) return null;
    return {
      frame: this.currentFrame,
      fps: this.header.framerate_den > 0
        ? this.header.framerate_num / this.header.framerate_den
        : 0,
      decodeTimes: this._decodeTimes,
      renderTimes: this._renderTimes,
      presentTimes: this._presentTimes,
      gopStats: gopTraceStats(),
      paceStats: paceTraceStats(),
      bandwidthEstimate: this.decoder.bandwidthEstimate,
      gopCacheSize: this.decoder.gopCacheSize,
      frameQueueLen: this.decoder.frameQueueLength,
    };
  }

  /** Log the one-time session profile. Called once the first frame has been
   *  drawn, which is the earliest point at which the GPU strings, the canvas
   *  backing store and the header are all known. */
  private _logPerfProfile(): void {
    if (!this.header) return;
    const gpu = this.renderer.debugInfo();
    const store = this.renderer.backingStore;
    this._perfConsole.logProfile({
      gpuRenderer: gpu.renderer,
      gpuVendor: gpu.vendor,
      maxTextureSize: gpu.maxTextureSize,
      videoW: this.header.width,
      videoH: this.header.height,
      fps: this.header.framerate_den > 0
        ? this.header.framerate_num / this.header.framerate_den
        : 0,
      pixelFormat: pixelFormatLabel(this.header.pixel_format),
      compression: compressionLabel(this.header.compression),
      audio: this.header.audio_codec !== 0
        ? `${audioLabel(this.header.audio_codec)} · ${this.header.audio_channels}ch · ${this.header.audio_sample_rate} Hz`
        : "none",
      decoderLabel: this.hasWorker ? "Web Worker" : "Main thread",
      streaming: this.decoder.streaming,
      audioBackend: this.decoder.audioBackend,
      scalingMode: this.renderer.scalingMode,
      crtPreset: this.renderer.crtDeluxe ? `deluxe:${this.renderer.crtDeluxe.preset}` : this.renderer.crtPreset,
      pixelAspect: this.renderer.pixelAspectRatio,
      canvasW: store.w,
      canvasH: store.h,
      devicePixelRatio: typeof window === "undefined" ? 1 : window.devicePixelRatio,
    });
  }

  /** Append to a rolling latency window, dropping the oldest sample past
   *  `TIMING_WINDOW`. Mutates in place: the overlay controller holds a
   *  reference to the array, not a copy. */
  private _pushTiming(window: number[], ms: number): void {
    window.push(ms);
    if (window.length > TIMING_WINDOW) window.shift();
  }

  /** Record how long the frame issued at `t0` took to reach the screen.
   *
   *  Skipped while a previous sample is still outstanding, so the window
   *  fills from a sparse sample of frames rather than every one — enough for
   *  a mean and a p95, without one rAF callback per decoded frame. */
  private _measurePresentation(t0: number): void {
    if (this._presentPending) return;
    this._presentPending = true;
    requestAnimationFrame(() => {
      this._presentPending = false;
      this._pushTiming(this._presentTimes, performance.now() - t0);
    });
  }

  /** @param sequential True only when the playback loop is advancing to the
   *   next frame. Lets `AudioPlayer` keep the running source instead of
   *   inferring "sequential vs seek" from wall-clock spacing, which
   *   misfires once frames take longer than 50 ms (CPU throttling). */
  private async showFrame(index: number, sequential = false): Promise<void> {
    if (!this.header) return;
    this._decodingFrame = true;
    try {
      const t0 = performance.now();
      // Use `decodeFrameAt()` to receive per-GOP dims alongside
      // the pixel buffer, so the WebGL texture + canvas can resize when the
      // underlying container's GOPs carry different dimensions (multi-res files
      // with per-GOP dimensions). `decodeFrame()` remains in the API but only
      // returns the pixel buffer — single-res callers can keep using it.
      const dec = await this.decoder.decodeFrameAt(index);
      const decodeMs = performance.now() - t0;
      const tRender = performance.now();
      this.renderer.uploadFrame(dec.pixels, dec.width, dec.height);
      this._pushTiming(
        this._renderTimes,
        this.renderer.timing.uploadMs + this.renderer.timing.drawMs,
      );
      // `uploadFrame` has only QUEUED the GL commands — the picture is not on
      // screen when it returns. The next animation frame runs after the
      // compositor has taken this one, so that delta is the closest portable
      // measure of upload-to-glass. Sampled one-at-a-time (see
      // `_presentPending`) so the measurement cannot congest the frame.
      this._measurePresentation(tRender);
      this._scrubberEl().value = String(index);
      // Time display (M:SS), not frame numbers. `data-frame` keeps the exact
      // position available for tests and the details overlay, so it tracks
      // every frame; the visible timecode only changes about once a second,
      // so writing it every frame is ~29 redundant reflows out of 30 at
      // 30 fps (docs/PERF.md, Pi 4 render path, 3.5).
      const infoEl = this._infoEl();
      infoEl.dataset.frame = String(index);
      const timecode = `${formatTimecode(index, this.header)} / ${formatTimecode(this.decoder.frameCount - 1, this.header)}`;
      if (timecode !== this._lastTimecode) {
        this._lastTimecode = timecode;
        infoEl.textContent = timecode;
      }

      // Track decode timing for live stats in details overlay.
      this._pushTiming(this._decodeTimes, decodeMs);

      // Keep the details overlay live during playback.
      this.overlay.render();

      // Only start audio while playing. Frame-stepping / scrubbing while
      // paused must stay silent — starting a new source per step would
      // audibly play every GOP crossed.
      const audio = this.decoder.lastAudio;
      if (this.playing && !dec.audioPcm && audio && audio.length > 0) {
        const gopStart = this.decoder.lastAudioStartFrame;
        const offset = gopAudioOffset(index, gopStart, this.header!);
        // Legacy FLAC only: the guard above excludes PCM, which goes through
        // scheduleGop on the shared timeline instead.
        this.audio.play(audio, offset, {
          sequential,
          audioKey: `${this.decoder.lastAudioStartFrame}:${audio.byteLength}:compressed`,
          startFrame: this.decoder.lastAudioStartFrame,
        });
      }
      // Refresh the prefetch pipeline during playback to ensure the
      // next GOP block's fetch+decode starts well before the current
      // frame queue is exhausted. This mitigates GOP-boundary hiccups.
      if (this.decoder.streaming) {
        this.decoder.refreshPrefetch();
      }
    } finally {
      this._decodingFrame = false;
    }
  }
}

/** Readiness signal for the watch page: the old status bar is replaced by
 *  an on-error popup, so the container carries `data-state` instead
 *  ("loading" / "streaming" / "loaded" / "error"). */
function setWatchState(state: string): void {
  const container = document.querySelector(".watch");
  if (container) container.setAttribute("data-state", state);
}

/** Show the error popup over the viewport (the status bar's replacement). */
function showError(msg: string): void {
  const popup = document.getElementById("error-popup");
  if (popup) {
    popup.textContent = msg;
    popup.hidden = false;
  }
  setWatchState("error");
}

/** Format a 0-based frame index as M:SS at the header's framerate. */
export function formatTimecode(frame: number, header: HeaderInfo): string {
  const seconds = Math.floor((frame * header.framerate_den) / header.framerate_num);
  const m = Math.floor(seconds / 60);
  const s = seconds % 60;
  return `${m}:${String(s).padStart(2, "0")}`;
}

function getEl<T extends HTMLElement>(id: string): T {
  return document.getElementById(id) as T;
}
