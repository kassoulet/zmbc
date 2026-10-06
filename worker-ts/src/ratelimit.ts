// Edge rate limiting (W15, OPUS.md 2026-09-28).
//
// The D1-backed limiter (`rate_limits` table) was the wrong tool for hot
// paths: every public catalog GET paid a D1 WRITE (Free plan: 100k rows
// written/day — one viral link exhausted the quota and a D1 error 429'd the
// whole site), `rate_limits` was never pruned, and rotating IPv6 defeated
// the per-IP counter anyway.
//
// This module uses the Workers **Rate Limiting binding** instead: counters
// live at the edge (same infrastructure as rate limiting rules), calls to
// `limit()` add no meaningful latency, and NO D1 write is involved. The
// binding's period is fixed at deploy time (10 or 60 s) and its limits are
// per-Cloudflare-location — permissive by design, which is the right
// trade-off for abuse control (as opposed to accurate accounting).
//
// Fallback: when the binding is not configured (local `wrangler dev`), an
// in-isolate fixed-window counter keeps dev behaviour identical. It resets
// on worker eviction and is per-colo by construction — fine for dev, never
// relied on in production.

import { Env } from './utils';

/** wrangler.toml [[ratelimits]] bindings, one per policy (S6). */
export type Limiter = 'RATE_LIMITER' | 'LOGIN_LIMITER' | 'UPLOAD_LIMITER' | 'REGISTER_LIMITER';

interface LimitResult {
  success: boolean;
}

/**
 * Check a rate limit. Returns true when the request is allowed.
 *
 * @param env Worker env (must carry RATE_LIMITER when configured)
 * @param key stable actor identifier, e.g. `cat:${ip}` or `login:ip:${ip}`
 * @param limit max calls allowed within `periodSecs`
 * @param periodSecs 10 or 60 for the binding; any value for the dev fallback
 * @param bindingName which edge binding enforces it. A binding's limit and
 *   period are fixed in wrangler.toml and `limit()` ignores per-call values
 *   (S6), so each policy needs its own binding — `limit`/`periodSecs` here
 *   must match that binding's config (they drive only the dev fallback).
 */
export async function rateLimit(
  env: Env,
  key: string,
  limit: number,
  periodSecs: number,
  bindingName: Limiter = 'RATE_LIMITER'
): Promise<boolean> {
  const binding = (env as unknown as Record<Limiter, { limit(cfg: { key: string }): Promise<LimitResult> } | undefined>)[
    bindingName
  ];
  if (binding && typeof binding.limit === 'function') {
    try {
      const res = await binding.limit({ key });
      return res.success !== false;
    } catch {
      // W15 lesson learned in reverse: an edge-limiter error must not take
      // the route down. Auth still gates everything mutating; a transient
      // binding failure fails OPEN here (the D1 limiter below was the
      // fail-closed-for-everyone one).
      return true;
    }
  }

  // ── Dev fallback: in-isolate fixed window ──────────────────────────
  // Module-scope map survives across requests in one isolate/colo.
  const now = Math.floor(Date.now() / 1000);
  const windowStart = now - (now % periodSecs);
  const bucketKey = `${bindingName}:${key}`;
  let entry = devBuckets.get(bucketKey);
  if (!entry || entry.windowStart !== windowStart) {
    entry = { windowStart, count: 0 };
    devBuckets.set(bucketKey, entry);
  }
  entry.count += 1;
  // Opportunistic pruning so the map cannot grow without bound in a
  // long-lived dev isolate.
  if (devBuckets.size > 10_000) {
    for (const [k, v] of devBuckets) {
      if (v.windowStart < windowStart) devBuckets.delete(k);
    }
  }
  return entry.count <= limit;
}

const devBuckets = new Map<string, { windowStart: number; count: number }>();
