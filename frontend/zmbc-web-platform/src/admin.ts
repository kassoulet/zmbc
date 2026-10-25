/**
 * Admin view — user management, video moderation, and the modification trail.
 */

import { escapeHtml } from "zmbc-web-player-shared/dom";
import { apiFetch, getCurrentUser, requireAuth } from "./auth";
import { apiBase } from "./media-base";
import { navigate } from "./router";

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
          <a href="/" class="back-btn" aria-label="Back to Browse">←</a>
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
              <div id="audit-table-container" class="admin-table-container">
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

async function checkAdminStatus(userId: string): Promise<boolean> {
  try {
    const base = apiBase();
    if (!base) return false;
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
    const base = apiBase();
    if (!base) throw new Error("API base not configured");

    const response = await apiFetch(`${base}/api/admin/users`);

    if (!response.ok) throw new Error("Failed to load users");

    const users: AdminUser[] = await response.json();

    containerEl.innerHTML = `
      <table class="admin-table">
        <thead>
          <tr>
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
    const base = apiBase();
    if (!base) throw new Error("API base not configured");

    const response = await apiFetch(`${base}/api/admin/videos`);

    if (!response.ok) throw new Error("Failed to load videos");

    const videos: AdminVideo[] = await response.json();

    containerEl.innerHTML = `
      <table class="admin-table">
        <thead>
          <tr>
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
              <td>${escapeHtml(v.title || "—")}</td>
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
    const base = apiBase();
    if (!base) throw new Error("API base not configured");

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
      </div>
      <div class="admin-report"></div>
    `;
    await loadReport(containerEl.querySelector(".admin-report") as HTMLElement, "GET");
  } catch (err: any) {
    containerEl.innerHTML = `<p class="admin-error">Failed to load stats: ${escapeHtml(err.message)}</p>`;
  }
}

/**
 * The modification trail (`GET /api/admin/audit`, Worker audit.ts): who
 * changed what, newest first. The changed fields come straight from each
 * entry's `detail` — see `describeAuditDetail`.
 */
export async function loadAudit(container: HTMLElement): Promise<void> {
  const containerEl = container.querySelector("#audit-table-container");
  if (!containerEl) return;
  containerEl.innerHTML = '<p class="admin-loading">Loading activity…</p>';

  try {
    const base = apiBase();
    if (!base) throw new Error("API base not configured");

    const response = await apiFetch(`${base}/api/admin/audit?limit=100`);
    if (!response.ok) throw new Error("Failed to load the activity trail");

    const data = (await response.json()) as { entries?: AdminAuditEntry[] };
    const entries = data.entries ?? [];

    if (entries.length === 0) {
      containerEl.innerHTML = '<p class="admin-loading">No changes recorded yet.</p>';
      return;
    }

    containerEl.innerHTML = `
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
  } catch (err: any) {
    containerEl.innerHTML = `<p class="admin-error">Failed to load the activity trail: ${escapeHtml(err.message)}</p>`;
  }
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
  const base = apiBase();
  if (!base) return;
  await apiFetch(`${base}/api/admin/users/${encodeURIComponent(userId)}/admin`, {
    method: "PATCH",
    headers: {
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ admin: makeAdmin }),
  });
}

async function updateVideoVisibility(key: string, visibility: string): Promise<void> {
  const base = apiBase();
  if (!base) return;
  await apiFetch(`${base}/api/admin/videos/${encodeURIComponent(key)}/visibility`, {
    method: "PATCH",
    headers: {
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ visibility }),
  });
}

async function deleteVideo(key: string): Promise<void> {
  const base = apiBase();
  if (!base) throw new Error("API base not configured");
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