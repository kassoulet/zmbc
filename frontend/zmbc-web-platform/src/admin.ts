/**
 * Admin view — user management, video moderation, and the modification trail.
 */

import { escapeHtml } from "zmbc-web-player-shared/dom";
import { apiFetch, getCurrentUser, requireAuth } from "./auth";
import { apiBase, resolveMediaUrl, resolveLinkUrl } from "./media-base";
import { navigate, routeHref } from "./router";
import type { EncodingReport, ReportGop } from "./encoding-report";

// Types
interface AdminUser {
  user_id: string;
  email: string;
  name: string;
  admin: boolean;
  created_at: number;
}

interface AdminAuditEntry {
  id: number;
  created_at: number;
  action: string;
  actor_id: string | null;
  actor_name: string | null;
  object_key: string | null;
  subject_id: string | null;
  detail: unknown;
}

interface AdminVideo {
  object_key: string;
  title: string;
  status: string;
  size: number;
  frame_count: number | null;
  gop_count: number | null;
  width: number | null;
  height: number | null;
  duration_ms: number | null;
  source_name: string | null;
  source_video_codec: string | null;
  source_audio_codec: string | null;
  source_size: number | null;
  source_bitrate_kbps: number | null;
  owner_id: string | null;
  created_at: number;
  moderated: boolean;
  visibility: string;
}

let _cleanup: (() => void) | null = null;

export function renderAdmin(container: HTMLElement): void {
  // Check auth first
  requireAuth(container, "access admin panel").then(async (allowed) => {
    if (!allowed) return;

    const user = await getCurrentUser();
    if (!user || !user.id) return;

    // Check if user is admin (for now, first user is admin)
    const isAdmin = await checkAdminStatus(user.id);
    if (!isAdmin) {
      navigate("/");
      return;
    }

    // Register cleanup
    (container as any).__adminCleanup = () => {};

    container.innerHTML = `
      <div class="admin-page">
        <div class="admin-topbar">
          <a href="${routeHref("/")}" class="back-btn" aria-label="Back to Browse">←</a>
          <div id="admin-auth-btn"></div>
          <div id="settings-slot"></div>
        </div>

        <div class="admin-body">
          <h1 class="admin-title">Admin Panel</h1>

          <div class="admin-tabs">
            <button class="admin-tab active" data-tab="users">👥 Users</button>
            <button class="admin-tab" data-tab="videos">🎬 Videos</button>
            <button class="admin-tab" data-tab="stats">📊 Stats</button>
            <button class="admin-tab" data-tab="audit">📝 Activity</button>
          </div>

          <div class="admin-tab-content">
            <div id="tab-users" class="admin-tab-panel active">
              <div class="admin-panel-header">
                <h2>User Management</h2>
                <button id="admin-refresh-users" class="admin-btn admin-btn-secondary">↻ Refresh</button>
              </div>
              <div id="users-table-container" class="admin-table-container">
                <p class="admin-loading">Loading users…</p>
              </div>
            </div>

            <div id="tab-videos" class="admin-tab-panel">
              <div class="admin-panel-header">
                <h2>Video Management</h2>
                <button id="admin-refresh-videos" class="admin-btn admin-btn-secondary">↻ Refresh</button>
              </div>
              <div id="videos-table-container" class="admin-table-container">
                <p class="admin-loading">Loading videos…</p>
              </div>
            </div>

            <div id="tab-stats" class="admin-tab-panel">
              <div class="admin-panel-header">
                <h2>Platform Statistics</h2>
              </div>
              <div id="stats-content" class="admin-stats">
                <p class="admin-loading">Loading stats…</p>
              </div>
            </div>

            <div id="tab-audit" class="admin-tab-panel">
              <div class="admin-panel-header">
                <h2>Recent Changes</h2>
                <button id="admin-refresh-audit" class="admin-btn admin-btn-secondary">↻ Refresh</button>
              </div>
              <p class="admin-note">Who changed what: uploads, metadata edits (with the fields that changed), visibility, deletes, admin and account actions. Kept for 180 days.</p>
              <div id="audit-table-container" class="admin-audit">
                <p class="admin-loading">Loading activity…</p>
              </div>
            </div>
          </div>
        </div>
      </div>
    `;

    // Render auth button
    const { renderAuthButton } = await import("./auth");
    const authBtnContainer = document.getElementById("admin-auth-btn");
    if (authBtnContainer) {
      renderAuthButton(authBtnContainer);
    }

    // Tab switching
    const tabs = container.querySelectorAll(".admin-tab");
    const panels = container.querySelectorAll(".admin-tab-panel");
    tabs.forEach((tab) => {
      tab.addEventListener("click", () => {
        const target = tab.getAttribute("data-tab");
        tabs.forEach((t) => t.classList.remove("active"));
        panels.forEach((p) => p.classList.remove("active"));
        tab.classList.add("active");
        container.querySelector(`#tab-${target}`)?.classList.add("active");
      });
    });

    // Load initial data
    await loadUsers(container);
    await loadVideos(container);
    await loadStats(container);
    await loadAudit(container);

    // Refresh buttons
    container.querySelector("#admin-refresh-users")?.addEventListener("click", () => loadUsers(container));
    container.querySelector("#admin-refresh-videos")?.addEventListener("click", () => loadVideos(container));
    container.querySelector("#admin-refresh-audit")?.addEventListener("click", () => loadAudit(container));
  });
}

/**
 * One video, admin-only: the catalog row, every object that shares its stem,
 * and its own slice of the trail. Route: `/admin-video?key=<object key>` — one
 * segment, because a nested path cannot load the app's relative assets.
 *
 * Deleting mirrors the Videos tab; the rest is read-only, because visibility
 * and row context stay in the list.
 */
export function renderAdminVideo(container: HTMLElement, key: string): void {
  (container as any).__adminVideoCleanup = () => {};

  requireAuth(container, "access admin panel").then(async (allowed) => {
    if (!allowed) return;

    const user = await getCurrentUser();
    if (!user || !user.id) return;
    if (!(await checkAdminStatus(user.id))) {
      navigate("/");
      return;
    }

    container.innerHTML = `
      <div class="admin-page">
        <div class="admin-topbar">
          <a href="${routeHref("/admin")}" class="back-btn" aria-label="Back to the admin panel">←</a>
          <div id="admin-auth-btn"></div>
          <div id="settings-slot"></div>
        </div>
        <div class="admin-body">
          <h1 class="admin-title" id="admin-video-title">Video</h1>
          <p class="admin-note"><code id="admin-video-key"></code></p>
          <div id="admin-video-body"><p class="admin-loading">Loading the video…</p></div>
          <h2 class="admin-section-title">Encoding report</h2>
          <div id="admin-video-report"><p class="admin-loading">Loading the encoding report…</p></div>
          <h2 class="admin-section-title">Activity for this video</h2>
          <div id="admin-video-audit"><p class="admin-loading">Loading activity…</p></div>
        </div>
      </div>
    `;

    const { renderAuthButton } = await import("./auth");
    const authBtnContainer = document.getElementById("admin-auth-btn");
    if (authBtnContainer) renderAuthButton(authBtnContainer);

    keyDisplay().textContent = key || "(no key)";
    await loadAdminVideo(container, key);
  }).catch((e) => {
    // A throw anywhere in that chain used to leave the page on "Loading the
    // video…" for ever: the reason reached the console, not the operator.
    container.innerHTML =
      `<div class="admin-page"><p class="admin-error">Could not open this video: ` +
      `${escapeHtml(String((e as Error)?.message ?? e))}</p></div>`;
  });
}

function keyDisplay(): HTMLElement {
  return document.getElementById("admin-video-key") as HTMLElement;
}

/** The objects beside a video: its stem carries all of them. */
export function videoSidecarKeys(objectKey: string): Array<{ label: string; key: string }> {
  const stem = objectKey.replace(/\.(zmbc|mkv)$/i, "");
  return [
    { label: "media", key: objectKey },
    { label: "thumbgrid", key: `${stem}-thumbgrid.avif` },
    { label: "poster", key: `${stem}.thumb.avif` },
    { label: "report", key: `${stem}.report.json` },
    { label: "metadata", key: `${stem}.meta.json` },
  ];
}

/** Object key of a video's encoding report — the `<stem>.report.json` sidecar
 *  the upload page wrote beside the rendition it encoded (what was encoded,
 *  how, and how it came out). `videoSidecarKeys` always carries one. */
export function encodingReportKey(objectKey: string): string {
  const report = videoSidecarKeys(objectKey).find((sidecar) => sidecar.label === "report");
  return report ? report.key : objectKey;
}

/** The report's media URL, as the Objects list and the Videos tab link it. */
export function encodingReportUrl(objectKey: string): string {
  return resolveMediaUrl(`/${encodingReportKey(objectKey)}`);
}

async function loadAdminVideo(container: HTMLElement, key: string): Promise<void> {
  const body = container.querySelector<HTMLElement>("#admin-video-body");
  const auditEl = container.querySelector<HTMLElement>("#admin-video-audit");
  if (!body || !auditEl) return;
  if (!key) {
    body.innerHTML = '<p class="admin-error">No video key given.</p>';
    auditEl.innerHTML = "";
    return;
  }

  try {
    const base = apiBase(); // "" = same-origin (dev server proxy)

    const res = await apiFetch(`${base}/api/admin/videos`);
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const videos = (await res.json()) as AdminVideo[];
    const video = videos.find((v) => v.object_key === key);

    if (!video) {
      body.innerHTML = `<p class="admin-error">Not in the catalog: <code>${escapeHtml(key)}</code></p>`;
      auditEl.innerHTML = "";
      return;
    }

    const titleEl = document.getElementById("admin-video-title");
    if (titleEl) titleEl.textContent = video.title || "(untitled)";

    const rows: Array<[string, string]> = [
      ["Status", escapeHtml(video.status)],
      ["Media type", video.object_key.endsWith(".mkv") ? "av1_mkv" : "zmbc"],
      ["Size", formatBytes(video.size)],
      ["Resolution", video.width && video.height ? `${video.width}×${video.height}` : "—"],
      ["Duration", formatDuration(video.duration_ms)],
      ["Frames", video.frame_count != null ? String(video.frame_count) : "—"],
      ["GOPs", video.gop_count != null ? String(video.gop_count) : "—"],
      ["Source", video.source_name
        ? escapeHtml(video.source_name) +
          (video.source_video_codec
            ? ` (${escapeHtml(video.source_video_codec)}${video.source_audio_codec ? ` + ${escapeHtml(video.source_audio_codec)}` : ""})`
            : "")
        : "—"],
      ["Source size", video.source_size != null ? formatBytes(video.source_size) : "—"],
      ["Source bitrate", video.source_bitrate_kbps != null ? `${video.source_bitrate_kbps} kbps` : "—"],
      ["Owner", `<code>${escapeHtml(video.owner_id || "—")}</code>`],
      ["Visibility", escapeHtml(video.visibility)],
      ["Moderated", video.moderated ? "yes" : "no"],
      ["Created", escapeHtml(new Date(video.created_at * 1000).toLocaleString())],
    ];

    body.innerHTML = `
      <div class="admin-video-grid">
        <table class="admin-table admin-kv">
          <tbody>
            ${rows.map(([label, value]) => `<tr><th>${label}</th><td>${value}</td></tr>`).join("")}
          </tbody>
        </table>
        <div class="admin-video-links">
          <h3 class="admin-section-title">Objects</h3>
          <ul class="admin-link-list">
            ${videoSidecarKeys(video.object_key)
              .map(
                (sidecar) =>
                  `<li><a class="admin-link" href="${escapeAttr(resolveMediaUrl(`/${sidecar.key}`))}" target="_blank" rel="noopener">${escapeHtml(
                    sidecar.label,
                  )}</a> <code class="admin-note-sm">${escapeHtml(sidecar.key)}</code></li>`,
              )
              .join("")}
            <li><a class="admin-link" href="${routeHref(`/watch?url=${encodeURIComponent(resolveLinkUrl(`/${video.object_key}`))}`)}">watch page</a></li>
            <li><a class="admin-link" href="${routeHref(`/studio?url=${encodeURIComponent(resolveLinkUrl(`/${video.object_key}`))}`)}">studio</a></li>
          </ul>
          <button class="admin-btn admin-btn-sm admin-btn-delete-video" id="admin-video-delete" type="button">🗑 Delete video</button>
        </div>
      </div>
    `;

    body.querySelector("#admin-video-delete")?.addEventListener("click", async (event) => {
      const btn = event.currentTarget as HTMLButtonElement;
      if (!confirm("Move this video to the trash? It will disappear from the catalog.")) return;
      btn.disabled = true;
      try {
        await deleteVideo(video.object_key);
        navigate("/admin");
      } catch (err: any) {
        btn.disabled = false;
        alert(`Delete failed: ${err.message}`);
      }
    });

    // The report lives in the media bucket, not the API: fetched on its own
    // so the facts above paint while it is on the wire.
    void loadEncodingReport(container.querySelector<HTMLElement>("#admin-video-report"), key);
    await loadVideoAudit(auditEl, base, key);
  } catch (err: any) {
    body.innerHTML = `<p class="admin-error">Failed to load the video: ${escapeHtml(err.message)}</p>`;
    auditEl.innerHTML = "";
  }
}

/** How many GOP rows the page renders before it says "and N more". A long
 *  capture has thousands; the point here is to see the shape, not to page a
 *  table nobody scrolls. The summary above it carries the totals. */
export const REPORT_GOP_ROWS = 200;

/** One value for a facts table; absent reads as a dash, never "undefined". */
const dash = (value: unknown): string =>
  value === null || value === undefined || value === "" ? "—" : String(value);

/** What the report says about the source file(s). */
export function encodingSourceRows(report: EncodingReport): Array<[string, string]> {
  const s = report.source;
  return [
    ["Source", s.files.map((f) => f.name).join(", ") || "—"],
    ["Container", s.container],
    ["Video codec", s.video_codec],
    ["Audio codec", dash(s.audio_codec)],
    ["Resolution", s.width && s.height ? `${s.width}×${s.height}` : "—"],
    [
      "Frame rate",
      // A rational rate reads better with its decimal: "70/1 (70.00 Hz)".
      s.framerate_value != null && s.framerate.includes("/")
        ? `${s.framerate} (${s.framerate_value.toFixed(2)} Hz)`
        : s.framerate,
    ],
    ["Frames", s.frame_count ? s.frame_count.toLocaleString() : "—"],
    ["Duration", s.duration_ms ? formatDuration(s.duration_ms) : "—"],
    ["Bitrate", s.bitrate_kbps != null ? `${s.bitrate_kbps.toLocaleString()} kbps` : "—"],
    ["Size", s.size_bytes ? formatBytes(s.size_bytes) : "—"],
  ];
}

/** How it was encoded: the codecs and their compression settings. */
export function encodingSettingsRows(report: EncodingReport): Array<[string, string]> {
  const { encoding } = report;
  const v = encoding.video;
  const a = encoding.audio;
  const rows: Array<[string, string]> = [
    ["Path", encoding.path],
    ["Video", v.codec],
    ["Compression", dash(v.compression)],
    ["Level", dash(v.compression_level)],
    ["GOP size", dash(v.gop_size)],
    ["Quantizer", dash(v.quantizer)],
    ["Keyframe every", v.keyframe_interval_secs != null ? `${v.keyframe_interval_secs} s` : "—"],
    ["Target bitrate", v.bitrate_kbps != null ? `${v.bitrate_kbps.toLocaleString()} kbps` : "—"],
    ["Max bitrate", v.max_bitrate_kbps != null ? `${v.max_bitrate_kbps.toLocaleString()} kbps` : "—"],
    ["Chroma", dash(v.chroma)],
    ["Bit depth", v.bit_depth != null ? `${v.bit_depth}-bit` : "—"],
    ["Speed", dash(v.speed)],
    ["Encoder", dash(v.encoder)],
    ["Audio", a ? a.codec : "—"],
    ["Audio effort", dash(a?.compression_level)],
    ["Audio bitrate", a?.bitrate_kbps != null ? `${a.bitrate_kbps} kbps` : "—"],
    ["Channels", dash(a?.channels)],
    ["Sample rate", a?.sample_rate_hz != null ? `${a.sample_rate_hz} Hz` : "—"],
    ["Encode time", encoding.elapsed_ms != null ? `${(encoding.elapsed_ms / 1000).toFixed(1)} s` : "—"],
  ];
  return rows;
}

/** The delivered file and its per-GOP breakdown. */
export function gopTableHtml(gops: ReportGop[], limit = REPORT_GOP_ROWS): string {
  if (gops.length === 0) {
    return '<p class="admin-loading">The report has no per-GOP detail for this video.</p>';
  }
  const shown = gops.slice(0, limit);
  return `
    <table class="admin-table admin-gop-table">
      <thead>
        <tr>
          <th>GOP</th>
          <th>Offset</th>
          <th>Size</th>
          <th>Frames</th>
          <th>Duration</th>
          <th>Bitrate</th>
          <th>Share</th>
        </tr>
      </thead>
      <tbody>
        ${shown
          .map(
            (g) => `<tr>
              <td>${g.index}</td>
              <td><code>${g.offset_bytes.toLocaleString()}</code></td>
              <td>${formatBytes(g.bytes)}</td>
              <td>${g.frames}</td>
              <td>${g.duration_ms != null ? formatDuration(g.duration_ms) : "—"}</td>
              <td>${g.bitrate_kbps != null ? `${g.bitrate_kbps.toLocaleString()} kbps` : "—"}</td>
              <td>${g.share_pct}%</td>
            </tr>`,
          )
          .join("")}
      </tbody>
    </table>
    ${gops.length > shown.length ? `<p class="admin-note">Showing the first ${shown.length} of ${gops.length} GOPs.</p>` : ""}
  `;
}

/** The whole report: source and settings side by side, totals, then the GOPs. */
export function encodingReportHtml(report: EncodingReport): string {
  const summary = report.gop_summary;
  const kv = (rows: Array<[string, string]>): string =>
    `<table class="admin-table admin-kv"><tbody>${rows
      .map(([label, value]) => `<tr><th>${escapeHtml(label)}</th><td>${escapeHtml(value)}</td></tr>`)
      .join("")}</tbody></table>`;

  return `
    <div class="admin-video-grid">
      <div><h3 class="admin-section-title">Source</h3>${kv(encodingSourceRows(report))}</div>
      <div><h3 class="admin-section-title">Settings</h3>${kv(encodingSettingsRows(report))}</div>
    </div>
    <p class="admin-note">
      Delivered ${escapeHtml(report.output.container)} · ${formatBytes(report.output.size_bytes)}
      ${report.output.bitrate_kbps != null ? ` · ${report.output.bitrate_kbps.toLocaleString()} kbps` : ""}
      · ${report.output.gop_count} GOP(s)
      ${summary ? ` · mean ${formatBytes(summary.mean_bytes)} per GOP (min ${formatBytes(summary.min_bytes)}, max ${formatBytes(summary.max_bytes)})` : ""}
      · generated ${escapeHtml(new Date(report.generated_at).toLocaleString())}
    </p>
    ${gopTableHtml(report.gops)}
  `;
}

/** Fetch `<stem>.report.json` from the media bucket and render it inline. */
async function loadEncodingReport(el: HTMLElement | null, objectKey: string): Promise<void> {
  if (!el) return;

  const stem = objectKey.replace(/\.(zmbc|mkv)$/i, "");
  const url = resolveMediaUrl(`/${stem}.report.json`);
  try {
    const res = await fetch(url, { signal: AbortSignal.timeout(15_000) });
    if (res.status === 404) {
      el.innerHTML = '<p class="admin-loading">No encoding report for this video.</p>';
      return;
    }
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    el.innerHTML = encodingReportHtml((await res.json()) as EncodingReport);
  } catch (err: any) {
    el.innerHTML = `<p class="admin-error">Could not load the encoding report: ${escapeHtml(err.message)}</p>`;
  }
}

/** Escape a value for a quoted HTML attribute. `escapeHtml` covers the
 *  markup-significant ones (<, >, &) but not the quote, which is exactly the
 *  one that can end an attribute. */
function escapeAttr(value: string): string {
  return escapeHtml(value).replace(/"/g, "&quot;").replace(/'/g, "&#39;");
}

async function loadVideoAudit(el: HTMLElement, base: string, key: string): Promise<void> {
  try {
    const res = await apiFetch(`${base}/api/admin/audit?key=${encodeURIComponent(key)}&limit=100`);
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const data = (await res.json()) as { entries?: AdminAuditEntry[] };
    const entries = data.entries ?? [];
    el.innerHTML =
      entries.length === 0
        ? '<p class="admin-loading">No changes recorded for this video yet.</p>'
        : auditTableHtml(entries);
  } catch (err: any) {
    el.innerHTML = `<p class="admin-error">Failed to load the activity: ${escapeHtml(err.message)}</p>`;
  }
}

async function checkAdminStatus(userId: string): Promise<boolean> {
  try {
    // An empty base is same-origin (the dev server proxies /api), not
    // "unconfigured": refusing here locked the whole panel out of local dev.
    const base = apiBase();
    const response = await apiFetch(`${base}/api/admin/check`);
    return response.ok;
  } catch {
    return false;
  }
}

async function loadUsers(container: HTMLElement): Promise<void> {
  const containerEl = container.querySelector("#users-table-container");
  if (!containerEl) return;
  containerEl.innerHTML = '<p class="admin-loading">Loading users…</p>';

  try {
    const base = apiBase(); // "" = same-origin (dev server proxy)

    const response = await apiFetch(`${base}/api/admin/users`);

    if (!response.ok) throw new Error("Failed to load users");

    const users: AdminUser[] = await response.json();

    containerEl.innerHTML = `
      <table class="admin-table">
        <thead>                  <tr>
                  <th>ID</th>
            <th>Email</th>
            <th>Name</th>
            <th>Admin</th>
            <th>Created</th>
            <th>Actions</th>
          </tr>
        </thead>
        <tbody>
          ${users.map((u) => `
            <tr>
              <td><code>${escapeHtml(u.user_id)}</code></td>
              <td>${escapeHtml(u.email)}</td>
              <td>${escapeHtml(u.name)}</td>
              <td><span class="admin-badge ${u.admin ? "badge-admin" : "badge-user"}">${u.admin ? "Admin" : "User"}</span></td>
              <td>${new Date(u.created_at * 1000).toLocaleDateString()}</td>
              <td>
                <button class="admin-btn admin-btn-sm admin-btn-toggle-admin" data-user-id="${escapeHtml(u.user_id)}" data-current="${u.admin}">
                  ${u.admin ? "Revoke Admin" : "Make Admin"}
                </button>
              </td>
            </tr>
          `).join("")}
        </tbody>
      </table>
    `;

    // Add event listeners for admin toggle buttons
    containerEl.querySelectorAll(".admin-btn-toggle-admin").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const userId = btn.getAttribute("data-user-id");
        const current = btn.getAttribute("data-current") === "true";
        await toggleAdmin(userId!, !current);
        await loadUsers(container);
      });
    });

  } catch (err: any) {
    containerEl.innerHTML = `<p class="admin-error">Failed to load users: ${escapeHtml(err.message)}</p>`;
  }
}

async function loadVideos(container: HTMLElement): Promise<void> {
  const containerEl = container.querySelector("#videos-table-container");
  if (!containerEl) return;
  containerEl.innerHTML = '<p class="admin-loading">Loading videos…</p>';

  try {
    const base = apiBase(); // "" = same-origin (dev server proxy)

    const response = await apiFetch(`${base}/api/admin/videos`);

    if (!response.ok) throw new Error("Failed to load videos");

    const videos: AdminVideo[] = await response.json();

    containerEl.innerHTML = `
      <table class="admin-table">
        <thead>                  <tr>
                  <th>Title</th>
            <th>Key</th>
            <th>Status</th>
            <th>Size</th>
            <th>Resolution</th>
            <th>Duration</th>
            <th>Frames</th>
            <th>GOPs</th>
            <th>Owner</th>
            <th>Moderated</th>
            <th>Visibility</th>
            <th>Actions</th>
          </tr>
        </thead>
        <tbody>
          ${videos.map((v) => `
            <tr>
              <td><a class="admin-link" href="${routeHref(`/admin-video?key=${encodeURIComponent(v.object_key)}`)}">${escapeHtml(v.title || "—")}</a></td>
              <td><code>${escapeHtml(v.object_key)}</code></td>
              <td><span class="admin-badge badge-status-${escapeHtml(v.status)}">${escapeHtml(v.status)}</span></td>
              <td>${formatBytes(v.size)}</td>
              <td>${v.width && v.height ? `${v.width}×${v.height}` : "—"}</td>
              <td>${formatDuration(v.duration_ms)}</td>
              <td>${v.frame_count ?? "—"}</td>
              <td>${v.gop_count ?? "—"}</td>
              <td><code>${escapeHtml(v.owner_id || "—")}</code></td>
              <td><span class="admin-badge ${v.moderated ? "badge-yes" : "badge-no"}">${v.moderated ? "Yes" : "No"}</span></td>
              <td><span class="admin-badge badge-vis-${escapeHtml(v.visibility)}">${escapeHtml(v.visibility)}</span></td>
              <td>
                <button class="admin-btn admin-btn-sm admin-btn-toggle-vis" data-key="${escapeHtml(v.object_key)}" data-vis="${escapeHtml(v.visibility)}">
                  ${v.visibility === "public" ? "Make Private" : "Make Public"}
                </button>
                <button class="admin-btn admin-btn-sm admin-btn-delete-video" data-key="${escapeHtml(v.object_key)}">🗑 Delete</button>
                <a class="admin-link" href="${escapeAttr(encodingReportUrl(v.object_key))}" target="_blank" rel="noopener"
                   title="The encoding report the upload wrote (${escapeHtml(encodingReportKey(v.object_key))})">report ↗</a>
              </td>
            </tr>
          `).join("")}
        </tbody>
      </table>
    `;

    // Add event listeners
    containerEl.querySelectorAll(".admin-btn-toggle-vis").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const key = btn.getAttribute("data-key");
        const currentVis = btn.getAttribute("data-vis");
        const newVis = currentVis === "public" ? "unlisted" : "public";
        await updateVideoVisibility(key!, newVis);
        await loadVideos(container);
      });
    });

    containerEl.querySelectorAll(".admin-btn-delete-video").forEach((btn) => {
      btn.addEventListener("click", async () => {
        if (!confirm("Move this video to the trash? It will disappear from the catalog.")) return;
        const key = btn.getAttribute("data-key");
        try {
          await deleteVideo(key!);
        } catch (err: any) {
          alert(`Delete failed: ${err.message}`);
        }
        await loadVideos(container);
      });
    });

  } catch (err: any) {
    containerEl.innerHTML = `<p class="admin-error">Failed to load videos: ${escapeHtml(err.message)}</p>`;
  }
}

async function loadStats(container: HTMLElement): Promise<void> {
  const containerEl = container.querySelector("#stats-content");
  if (!containerEl) return;

  try {
    const base = apiBase(); // "" = same-origin (dev server proxy)

    const response = await apiFetch(`${base}/api/admin/stats`);

    if (!response.ok) throw new Error("Failed to load stats");

    const stats = await response.json();

    containerEl.innerHTML = `
      <div class="admin-stats-grid">
        <div class="admin-stat-card">
          <span class="admin-stat-value">${stats.totalUsers ?? 0}</span>
          <span class="admin-stat-label">Total Users</span>
        </div>
        <div class="admin-stat-card">
          <span class="admin-stat-value">${stats.totalVideos ?? 0}</span>
          <span class="admin-stat-label">Total Videos</span>
        </div>
        <div class="admin-stat-card">
          <span class="admin-stat-value">${formatBytes(stats.totalStorageBytes ?? 0)}</span>
          <span class="admin-stat-label">Total Storage</span>
        </div>
        <div class="admin-stat-card">
          <span class="admin-stat-value">${stats.moderatedVideos ?? 0}</span>
          <span class="admin-stat-label">Moderated Videos</span>
        </div>
        <div class="admin-stat-card">
          <span class="admin-stat-value">${stats.totalWatches ?? 0}</span>
          <span class="admin-stat-label">Watches</span>
        </div>
        <div class="admin-stat-card">
          <span class="admin-stat-value">${stats.uniqueViewers ?? 0}</span>
          <span class="admin-stat-label">Unique Viewers</span>
        </div>
        <div class="admin-stat-card">
          <span class="admin-stat-value">${stats.watchesToday ?? 0}</span>
          <span class="admin-stat-label">Watches Today</span>
        </div>
        <div class="admin-stat-card">
          <span class="admin-stat-value">${formatWatchDuration(stats.totalWatchSeconds ?? 0)}</span>
          <span class="admin-stat-label">Watch Time</span>
        </div>
      </div>
      ${topWatchedHtml(stats.topWatches ?? [])}
      <div class="admin-report"></div>
      <div class="admin-watch-trace"></div>
    `;
    await loadReport(containerEl.querySelector(".admin-report") as HTMLElement, "GET");
    await loadWatchTrace(containerEl.querySelector(".admin-watch-trace") as HTMLElement);
  } catch (err: any) {
    containerEl.innerHTML = `<p class="admin-error">Failed to load stats: ${escapeHtml(err.message)}</p>`;
  }
}

interface WatchTotal {
  object_key: string;
  /** Catalogue title; absent for a direct URL that was never catalogued. */
  title?: string | null;
  watches: number;
  viewers: number;
  /** Watch time: the summed runtime the Worker stamped on each event. */
  seconds?: number;
}

/** Compact watch time for a stat card or a chart row. */
function formatWatchDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return "0 s";
  if (seconds < 60) return `${Math.round(seconds)} s`;
  if (seconds < 3600) return `${Math.round(seconds / 60)} min`;
  const hours = Math.floor(seconds / 3600);
  const mins = Math.round((seconds % 3600) / 60);
  return mins > 0 ? `${hours} h ${mins} min` : `${hours} h`;
}

/**
 * Watches per video: one bar per video, scaled to the busiest so the shape of
 * the distribution reads at a glance. The count and viewer number stay beside
 * each bar — the chart illustrates the `topWatches` numbers, it does not
 * replace them.
 */
function topWatchedHtml(top: WatchTotal[]): string {
  if (top.length === 0) return "";
  const max = Math.max(...top.map((t) => t.watches), 1);
  return `
    <div class="admin-panel-header"><h3>Watches per video</h3></div>
    <div class="admin-watch-chart" role="list">
      ${top
        .map((t) => {
          const label = t.title?.trim() || t.object_key;
          // Floor the width so a single watch is still a visible bar.
          const width = Math.max(2, Math.round((t.watches / max) * 100));
          return `<div class="admin-watch-row" role="listitem">
        <span class="admin-watch-label">${escapeHtml(label)}</span>
        <span class="admin-watch-track"><span class="admin-watch-bar" style="width:${width}%"></span></span>
        <span class="admin-watch-value">${t.watches} ${t.watches === 1 ? "watch" : "watches"} · ${t.viewers} ${t.viewers === 1 ? "viewer" : "viewers"} · ${formatWatchDuration(t.seconds ?? 0)}</span>
      </div>`;
        })
        .join("\n      ")}
    </div>`;
}

interface AdminWatchEntry {
  id: number;
  created_at: number;
  object_key: string;
  user_id: string | null;
  name: string | null;
  ip: string;
}

/**
 * The watch trace (`GET /api/admin/watch`, Worker watch.ts): who watched
 * what, newest first. The address is the anonymous viewer's only identity;
 * a signed-in one also shows the account. Kept 180 days.
 */
export async function loadWatchTrace(el: HTMLElement): Promise<void> {
  el.innerHTML = '<p class="admin-loading">Loading watches…</p>';

  try {
    const base = apiBase(); // "" = same-origin (dev server proxy)
    const response = await apiFetch(`${base}/api/admin/watch?limit=50`);
    if (!response.ok) throw new Error("Failed to load watches");

    const data = (await response.json()) as { entries?: AdminWatchEntry[] };
    const entries = data.entries ?? [];

    el.innerHTML = `
      <div class="admin-panel-header">
        <h3>Recent watches</h3>
        <span class="admin-note">Kept 180 days</span>
      </div>
      ${entries.length === 0
        ? '<p class="admin-note">No watch recorded yet.</p>'
        : `<div class="admin-table-container">
            <table class="admin-table">
              <thead>
                <tr><th>When</th><th>Video</th><th>Viewer</th><th>Address</th></tr>
              </thead>
              <tbody>
                ${entries
                  .map(
                    (e) => `<tr>
                  <td>${escapeHtml(new Date(e.created_at * 1000).toLocaleString())}</td>
                  <td><code class="admin-note-sm">${escapeHtml(e.object_key)}</code></td>
                  <td>${e.name ? escapeHtml(e.name) : e.user_id ? `<code class="admin-note-sm">${escapeHtml(e.user_id)}</code>` : "anonymous"}</td>
                  <td><code class="admin-note-sm">${escapeHtml(e.ip)}</code></td>
                </tr>`,
                  )
                  .join("\n                ")}
              </tbody>
            </table>
          </div>`}
    `;
  } catch (err: any) {
    el.innerHTML = `<p class="admin-error">Failed to load watches: ${escapeHtml(err.message)}</p>`;
  }
}

/**
 * The modification trail (`GET /api/admin/audit`, Worker audit.ts): who
 * changed what, newest first. The changed fields come straight from each
 * entry's `detail` — see `describeAuditDetail`.
 */
export async function loadAudit(container: HTMLElement): Promise<void> {
  const containerEl = container.querySelector<HTMLElement>("#audit-table-container");
  if (!containerEl) return;
  containerEl.innerHTML = '<p class="admin-loading">Loading activity…</p>';

  try {
    const base = apiBase(); // "" = same-origin (dev server proxy)

    const response = await apiFetch(`${base}/api/admin/audit?limit=100`);
    if (!response.ok) throw new Error("Failed to load the activity trail");

    const data = (await response.json()) as { entries?: AdminAuditEntry[] };
    renderAuditView(containerEl, data.entries ?? []);
  } catch (err: any) {
    containerEl.innerHTML = `<p class="admin-error">Failed to load the activity trail: ${escapeHtml(err.message)}</p>`;
  }
}

/** What the tab is currently showing. Filtering happens in the browser over
 *  the page already fetched — the API returns the newest 100, and paging is
 *  not what an operator reading recent changes needs. */
export interface AuditFilter {
  /** An exact action (`video.update`), or "" for all of them. */
  action: string;
  /** Case-insensitive substring of the video key, or "" for all. */
  key: string;
}

/** The rows a filter leaves, newest first (the API's order, untouched). */
export function filterAuditEntries(
  entries: AdminAuditEntry[],
  filter: Partial<AuditFilter>,
): AdminAuditEntry[] {
  const action = (filter.action ?? "").trim();
  const key = (filter.key ?? "").trim().toLowerCase();
  return entries.filter((entry) => {
    if (action && entry.action !== action) return false;
    if (key && !(entry.object_key ?? "").toLowerCase().includes(key)) return false;
    return true;
  });
}

/** The action choices for the filter: what is actually in the trail, labelled,
 *  sorted by label so the list reads like the table's Action column. */
export function auditActionOptions(
  entries: AdminAuditEntry[],
): Array<{ value: string; label: string }> {
  const actions = [...new Set(entries.map((e) => e.action))];
  return actions
    .map((value) => ({ value, label: auditActionLabel(value) }))
    .sort((a, b) => a.label.localeCompare(b.label));
}

/** The trail plus its filter bar. Only the rows region re-renders while
 *  filtering, so typing in the key box never loses focus. */
function renderAuditView(el: HTMLElement, entries: AdminAuditEntry[]): void {
  if (entries.length === 0) {
    el.innerHTML = '<p class="admin-loading">No changes recorded yet.</p>';
    return;
  }

  const options = auditActionOptions(entries)
    .map((o) => `<option value="${escapeHtml(o.value)}">${escapeHtml(o.label)}</option>`)
    .join("");

  el.innerHTML = `
    <div class="admin-filters">
      <label class="admin-filter">Action
        <select class="admin-filter-action">
          <option value="">All actions</option>
          ${options}
        </select>
      </label>
      <label class="admin-filter">Video
        <input class="admin-filter-key" type="search" placeholder="key contains…" />
      </label>
      <span class="admin-filter-count" role="status"></span>
    </div>
    <div class="admin-table-container">
      <div class="admin-audit-rows"></div>
    </div>
  `;

  const select = el.querySelector(".admin-filter-action") as HTMLSelectElement | null;
  const input = el.querySelector(".admin-filter-key") as HTMLInputElement | null;
  const rows = el.querySelector<HTMLElement>(".admin-audit-rows");
  const count = el.querySelector(".admin-filter-count") as HTMLElement | null;
  if (!rows) return;

  // Kept outside the rows so the label always reflects the full trail.
  const filter: AuditFilter = { action: "", key: "" };
  const apply = (): void => {
    const shown = filterAuditEntries(entries, filter);
    rows.innerHTML = auditTableHtml(shown);
    if (count) {
      count.textContent = shown.length === entries.length
        ? `${entries.length} entr${entries.length === 1 ? "y" : "ies"}`
        : `${shown.length} of ${entries.length} entries`;
    }
  };

  select?.addEventListener("change", () => {
    filter.action = select.value;
    apply();
  });
  input?.addEventListener("input", () => {
    filter.key = input.value;
    apply();
  });

  apply();
}

/** The rows themselves; `[]` says the filter matched nothing rather than
 *  pretending the trail is empty. */
export function auditTableHtml(entries: AdminAuditEntry[]): string {
  if (entries.length === 0) {
    return '<p class="admin-loading">No changes match this filter.</p>';
  }
  return `
    <table class="admin-table">
      <thead>
        <tr>
          <th>When</th>
          <th>Who</th>
          <th>Action</th>
          <th>Video</th>
          <th>What changed</th>
        </tr>
      </thead>
      <tbody>
        ${entries.map((entry) => {
          const lines = describeAuditDetail(entry);
          return `
          <tr data-action="${escapeHtml(entry.action)}">
            <td>${escapeHtml(new Date(entry.created_at * 1000).toLocaleString())}</td>
            <td>${escapeHtml(auditActor(entry))}${entry.actor_id ? ` <code>${escapeHtml(entry.actor_id)}</code>` : ""}${
              entry.subject_id ? `<br><span class="admin-note-sm">on <code>${escapeHtml(entry.subject_id)}</code></span>` : ""
            }</td>
            <td><span class="admin-badge">${escapeHtml(auditActionLabel(entry.action))}</span></td>
            <td>${entry.object_key ? `<code>${escapeHtml(entry.object_key)}</code>` : "—"}</td>
            <td>${lines.length ? lines.map((l) => escapeHtml(l)).join("<br>") : "—"}</td>
          </tr>`;
        }).join("")}
      </tbody>
    </table>
  `;
}

/** Who did it: the recorded display name, else the account id, else the
 *  service that acted without an account (the daily job). */
export function auditActor(entry: AdminAuditEntry): string {
  return entry.actor_name || entry.actor_id || "system";
}

const AUDIT_ACTION_LABELS: Record<string, string> = {
  "video.upload": "Uploaded",
  "video.update": "Edited metadata",
  "video.visibility": "Set visibility",
  "video.delete": "Deleted",
  "video.recompress": "Recompressed",
  "video.thumbgrid_regenerate": "Queued thumbgrid",
  "account.register": "Registered",
  "account.role": "Changed role",
  "catalog.backfill": "Backfilled ids",
};

/** A readable name for an action, falling back to the raw `video.foo`. */
export function auditActionLabel(action: string): string {
  return AUDIT_ACTION_LABELS[action] ?? action;
}

/** One value as it appears in a change line; long text is clipped, an absent
 *  value reads as a dash rather than "undefined". */
function auditValue(value: unknown): string {
  if (value === null || value === undefined || value === "") return "—";
  if (Array.isArray(value)) return value.map((v) => String(v)).join(", ");
  const text = String(value);
  return text.length > 60 ? `${text.slice(0, 57)}…` : text;
}

/**
 * The entry's `detail` as human lines: `title: Old → New` for an edit, the
 * trashed objects for a delete, the new value for a flag. Unknown shapes fall
 * back to the raw JSON so a new action is still visible before this list is
 * taught about it.
 */
export function describeAuditDetail(entry: AdminAuditEntry): string[] {
  const detail = entry.detail;
  if (!detail || typeof detail !== "object") return [];
  const d = detail as Record<string, unknown>;
  const out: string[] = [];

  // A metadata edit: only the fields that actually changed arrive here.
  if (d.changes && typeof d.changes === "object") {
    for (const [field, change] of Object.entries(
      d.changes as Record<string, { from?: unknown; to?: unknown }>,
    )) {
      out.push(`${field}: ${auditValue(change?.from)} → ${auditValue(change?.to)}`);
    }
  }
  if (Array.isArray(d.trashed) && d.trashed.length > 0) {
    out.push(`${d.trashed.length} object(s) moved to trash`);
  }
  if (Array.isArray(d.deleted) && d.deleted.length > 0) {
    out.push(`${d.deleted.length} object(s) deleted`);
  }
  if (typeof d.visibility === "string") out.push(`visibility → ${d.visibility}`);
  if (typeof d.admin === "boolean") out.push(`admin → ${d.admin ? "yes" : "no"}`);
  if (typeof d.from_bytes === "number" && typeof d.to_bytes === "number") {
    out.push(`${formatBytes(d.from_bytes)} → ${formatBytes(d.to_bytes)}`);
  }
  if (typeof d.media_type === "string") {
    out.push(`media ${d.media_type}${typeof d.size === "number" ? ` · ${formatBytes(d.size)}` : ""}`);
  }
  if (typeof d.updated === "number") out.push(`${d.updated} video(s) backfilled`);
  if (typeof d.via === "string") out.push(`via ${d.via}`);

  return out.length > 0 ? out : [JSON.stringify(d)];
}

/** The daily operator report (Worker report.ts): bucket sweep + digest.
 *  GET shows the stored one; "Run now" POSTs a fresh sweep (never mailed). */
export async function loadReport(el: HTMLElement, method: "GET" | "POST"): Promise<void> {
  try {
    const response = await apiFetch(`${apiBase()}/api/admin/report`, {
      method,
    });
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    const r = await response.json();
    // The report caps the stored lists (200); the *_count fields hold the
    // real totals (older stored reports lack them).
    const list = (title: string, items: string[], total = items.length) =>
      `<h4>${title} (${total})</h4>` +
      (items.length ? `<ul>${items.map((i) => `<li><code>${escapeHtml(i)}</code></li>`).join("")}</ul>` : "");
    el.innerHTML = `
      <h3>Bucket sweep</h3>
      <p>${r ? `Last run ${new Date(r.run_at * 1000).toLocaleString()} · ${r.scanned} object(s) scanned` : "Never run yet."}
        <button class="admin-btn admin-btn-sm admin-report-run">Run now</button></p>
      ${r ? list("Unregistered files", r.orphans.map((o: { key: string; size: number }) => `${o.key} (${formatBytes(o.size)})`), r.orphan_count ?? r.orphans.length) + list("Catalogued but missing", r.missing, r.missing_count ?? r.missing.length) : ""}
    `;
  } catch (err: any) {
    el.innerHTML = `<p class="admin-error">Failed to load the bucket sweep: ${escapeHtml(err.message)}</p>`;
  }
  el.querySelector(".admin-report-run")?.addEventListener("click", () => {
    el.innerHTML = `<p class="admin-loading">Sweeping the bucket…</p>`;
    loadReport(el, "POST");
  });
}

async function toggleAdmin(userId: string, makeAdmin: boolean): Promise<void> {
  const base = apiBase(); // "" = same-origin
  await apiFetch(`${base}/api/admin/users/${encodeURIComponent(userId)}/admin`, {
    method: "PATCH",
    headers: {
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ admin: makeAdmin }),
  });
}

async function updateVideoVisibility(key: string, visibility: string): Promise<void> {
  const base = apiBase(); // "" = same-origin
  await apiFetch(`${base}/api/admin/videos/${encodeURIComponent(key)}/visibility`, {
    method: "PATCH",
    headers: {
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ visibility }),
  });
}

async function deleteVideo(key: string): Promise<void> {
  const base = apiBase(); // "" = same-origin
  const response = await apiFetch(`${base}/api/admin/videos/${encodeURIComponent(key)}`, {
    method: "DELETE",
  });
  if (!response.ok) {
    const data = await response.json().catch(() => ({}));
    throw new Error(data.error || `HTTP ${response.status}`);
  }
}

function formatDuration(ms: number | null): string {
  if (ms == null || !Number.isFinite(ms) || ms <= 0) return "—";
  const total = Math.round(ms / 1000);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const mm = h > 0 ? String(m).padStart(2, "0") : String(m);
  return h > 0 ? `${h}:${mm}:${String(s).padStart(2, "0")}` : `${mm}:${String(s).padStart(2, "0")}`;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GB`;
}