// zmbc-worker TypeScript entry point
// Cloudflare Worker with Hono router
//
// 2026-09-28 review fixes wired here:
// - W14: an exact-origin CORS allowlist with OPTIONS preflight answers
//   (Bearer auth needs no cookies, so credentials stay disabled).
// - W19: `/api/admin/users/:id/admin` matches the frontend call.
// - W2: `/api/process` is admin-gated and returns 501 — the Rust
//   counterpart was an unauthenticated R2-writing decode oracle.

import { Hono } from 'hono';
import { Env } from './utils';

import { getCatalog } from './catalog';
import { presignUpload } from './presign';
import { uploadComplete } from './upload_complete';
import { updateMetadata } from './update_metadata';
import { register, login, logout } from './login';
import {
  adminCheck,
  listUsers,
  toggleAdmin,
  listVideos,
  updateVideoVisibility,
  deleteVideo,
  adminStats
} from './admin';
import { requireAdmin } from './admin_auth';
import { adminReport, runReport, sweepStaging, pruneD1 } from './report';

const app = new Hono<{ Bindings: Env }>();

// ── CORS (W14) ─────────────────────────────────────────────────────────────
// Exact-match allowlist shared with the origin checker in auth.ts.
const ALLOWED_ORIGINS = new Set([
  'https://lowres.stream',
  'https://www.lowres.stream',
]);

function corsHeaders(req: Request, env: Env): Record<string, string> {
  const origin = req.headers.get('Origin');
  const allowed =
    (origin && ALLOWED_ORIGINS.has(origin)) ||
    (env.ENVIRONMENT === 'development' &&
      (origin === 'http://localhost:5173' ||
        origin === 'http://127.0.0.1:5173' ||
        (env.DEV_ORIGIN && origin === env.DEV_ORIGIN)));
  if (!origin || !allowed) return {};
  return {
    'Access-Control-Allow-Origin': origin,
    'Access-Control-Allow-Methods': 'GET, POST, PATCH, DELETE, OPTIONS',
    'Access-Control-Allow-Headers': 'Authorization, Content-Type',
    'Access-Control-Max-Age': '86400',
    Vary: 'Origin',
  };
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

// Auth endpoints
app.post('/api/auth/register', async (c) => register(c.req.raw, c.env));
app.post('/api/auth/login', async (c) => login(c.req.raw, c.env));
app.post('/api/auth/logout', async (c) => logout(c.req.raw, c.env));

// Upload endpoints (JWT-gated)
app.post('/api/presign-upload', async (c) => presignUpload(c.req.raw, c.env));
app.post('/api/upload-complete', async (c) => uploadComplete(c.req.raw, c.env));
app.patch('/api/catalog/:key', async (c) => updateMetadata(c.req.raw, c.env, c.req.param()));

// Legacy processing endpoint — W2: admin-gated stub. The real pipeline is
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

export default {
  fetch: app.fetch,
  // Daily: stale-staging cleanup and D1 pruning, then the operator report
  // (bucket sweep + digest mail, report.ts). A failed cleanup must not cost
  // the report.
  async scheduled(_event: ScheduledController, env: Env, ctx: ExecutionContext): Promise<void> {
    const now = Math.floor(Date.now() / 1000);
    ctx.waitUntil(
      sweepStaging(env, now)
        .catch((e) => console.error('staging sweep failed', e))
        .then(() => pruneD1(env, now))
        .catch((e) => console.error('D1 prune failed', e))
        .then(() => runReport(env, now, true))
    );
  },
};
