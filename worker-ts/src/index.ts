// zmbc-worker TypeScript entry point
// Cloudflare Worker with Hono router
//
// Security properties wired here:
// - An exact-origin CORS allowlist with OPTIONS preflight answers.
//   The session is an HttpOnly cookie, so allowlisted origins get
//   `Allow-Credentials: true` (always with the exact Origin, never `*`).
// - `/api/admin/users/:id/admin` matches the frontend call.
// - `/api/process` is admin-gated and returns 501 — it must never become an
//   unauthenticated R2-writing decode oracle.

import { Hono } from 'hono';
import type { Context } from 'hono';
import { Env } from './utils';

import { getCatalog } from './catalog';
import { presignUpload } from './presign';
import { uploadComplete } from './upload_complete';
import { uploadOk } from './upload_ok';

import { updateMetadata } from './update_metadata';
import { register, login, logout, me } from './login';
import {
  adminCheck,
  listUsers,
  toggleAdmin,
  listVideos,
  listAudit,
  updateVideoVisibility,
  deleteVideo,
  adminStats,
  regenerateThumbgrid,
  resolveShortId,
  backfillShortIds
} from './admin';
import { requireAdmin } from './admin_auth';
import { isAllowedOrigin } from './auth';
import { adminReport, runReport, pruneD1 } from './report';
import { recordWatch, listWatch } from './watch';

const app = new Hono<{ Bindings: Env }>();

// ── CORS ───────────────────────────────────────────────────────────────────
// Exact-match allowlist shared with the origin checker in auth.ts.
function corsHeaders(req: Request, env: Env): Record<string, string> {
  const origin = req.headers.get('Origin');
  if (!origin || !isAllowedOrigin(env, origin)) return {};
  return {
    'Access-Control-Allow-Origin': origin,
    'Access-Control-Allow-Credentials': 'true',
    'Access-Control-Allow-Methods': 'GET, POST, PATCH, DELETE, OPTIONS',
    'Access-Control-Allow-Headers': 'Authorization, Content-Type',
    'Access-Control-Max-Age': '86400',
    Vary: 'Origin',
  };
}

/**
 * The runtime's ExecutionContext, when there is one.
 *
 * `c.executionCtx` throws outside a Worker (the vitest harness calls
 * `app.fetch` directly), and the routes that pass it on treat `undefined` as
 * "run the best-effort work inline instead of deferring it".
 */
function executionCtx(
  c: Context<{ Bindings: Env }>
): Context<{ Bindings: Env }>['executionCtx'] | undefined {
  try {
    return c.executionCtx;
  } catch {
    return undefined;
  }
}

// Preflight for every API route.
app.options('/api/*', (c) => new Response(null, { status: 204, headers: corsHeaders(c.req.raw, c.env) }));

// Attach CORS headers to API responses.
app.use('/api/*', async (c, next) => {
  await next();
  const headers = corsHeaders(c.req.raw, c.env);
  for (const [k, v] of Object.entries(headers)) {
    c.res.headers.set(k, v);
  }
});

// Health check
app.get('/', (c) => c.text('zmbc-worker TypeScript up'));
app.get('/health', (c) => c.text('ok'));

// Public catalog API
app.get('/api/catalog', async (c) => getCatalog(c.req.raw, c.env));

// Public: record one watch (`watch.ts`). The player fires it once per
// playback start; the response is irrelevant to it (202).
app.post('/api/watch', async (c) => recordWatch(c.req.raw, c.env));

// Auth endpoints
app.post('/api/auth/register', async (c) => register(c.req.raw, c.env));
app.post('/api/auth/login', async (c) => login(c.req.raw, c.env));
app.post('/api/auth/logout', async (c) => logout(c.req.raw, c.env));
app.get('/api/auth/me', async (c) => me(c.req.raw, c.env));

// Upload endpoints (session-gated)
app.post('/api/presign-upload', async (c) => presignUpload(c.req.raw, c.env));
app.post('/api/upload-complete', async (c) => uploadComplete(c.req.raw, c.env, executionCtx(c)));
// Quota pre-check the frontend calls before starting an upload/transcode.
// It answers from the same hourly/daily counters presign enforces, but
// strictly read-only: it spends no quota and mints no pending_uploads grant,
// so it is a separate route, not a flag on presign.
app.post('/api/auth/upload-ok', async (c) => uploadOk(c.req.raw, c.env));
app.patch('/api/catalog/:key', async (c) => updateMetadata(c.req.raw, c.env, c.req.param()));

// Legacy processing endpoint — admin-gated stub. The real pipeline is
// upload-complete's server-side validation; this route exists only so old
// clients get a clean 501 instead of an R2-writing decode oracle.
app.post('/api/process', async (c) => {
  const admin = await requireAdmin(c.env, c.req.raw);
  if (!admin) {
    return c.json({ error: 'admin required' }, 403);
  }
  return c.json({ error: 'processing moved to /api/upload-complete' }, 501);
});

// Admin endpoints (JWT + DB-backed admin role)
app.get('/api/admin/check', async (c) => adminCheck(c.req.raw, c.env));
app.get('/api/admin/users', async (c) => listUsers(c.req.raw, c.env));
app.patch('/api/admin/users/:id/admin', async (c) => toggleAdmin(c.req.raw, c.env, c.req.param()));
app.get('/api/admin/videos', async (c) => listVideos(c.req.raw, c.env));
app.patch('/api/admin/videos/:key/visibility', async (c) => updateVideoVisibility(c.req.raw, c.env, c.req.param()));
app.delete('/api/admin/videos/:key', async (c) => deleteVideo(c.req.raw, c.env, c.req.param()));
app.get('/api/admin/stats', async (c) => adminStats(c.req.raw, c.env));
app.get('/api/admin/report', async (c) => adminReport(c.req.raw, c.env));
app.post('/api/admin/report', async (c) => adminReport(c.req.raw, c.env));
app.post('/api/admin/thumbgrid/regenerate', async (c) => regenerateThumbgrid(c.req.raw, c.env));
app.post('/api/admin/backfill', async (c) => backfillShortIds(c.req.raw, c.env));
app.get('/api/admin/audit', async (c) => listAudit(c.req.raw, c.env));
app.get('/api/admin/watch', async (c) => listWatch(c.req.raw, c.env));

// Public: resolve short ID to full video URL
app.get('/api/resolve', async (c) => resolveShortId(c.req.raw, c.env));

export default {
  fetch: app.fetch,
  // Daily: D1 pruning, then the operator report (bucket sweep + digest mail,
  // report.ts). A failed prune must not cost the report.
  async scheduled(_event: ScheduledController, env: Env, ctx: ExecutionContext): Promise<void> {
    const now = Math.floor(Date.now() / 1000);
    ctx.waitUntil(
      pruneD1(env, now)
        .catch((e) => console.error('D1 prune failed', e))
        .then(() => runReport(env, now, true))
    );
  },
};
