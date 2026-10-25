import { describe, it, expect } from 'vitest';
import { Env } from '../utils';
import { checkUploadRateLimit, checkCatalogRateLimit } from '../utils';
import { makeEnv, FakeD1, FakeR2 } from './helpers';

describe('admin rate-limit bypass', () => {
  it('lets an admin bypass the upload burst tier', async () => {
    const d1 = new FakeD1({ routes: [] });
    const bucket = new FakeR2();
    const env = makeEnv({
      d1,
      bucket,
      adminBypassActorId: 'u-admin',
    });

    const callCount = { n: 0 };
    (env as unknown as Record<string, unknown>).RATE_LIMITER = {
      limit: async () => { callCount.n += 1; return { success: false }; },
    } as Env['RATE_LIMITER'];
    (env as unknown as Record<string, unknown>).LOGIN_LIMITER = {
      limit: async () => { callCount.n += 1; return { success: false }; },
    } as Env['LOGIN_LIMITER'];
    (env as unknown as Record<string, unknown>).UPLOAD_LIMITER = {
      limit: async () => { callCount.n += 1; return { success: false }; },
    } as Env['UPLOAD_LIMITER'];

    const allowed = await checkUploadRateLimit('u-admin', env);
    expect(callCount.n).toBe(0);
    expect(allowed).toBe(true);
  });

  it('lets an admin bypass the catalog public limiter', async () => {
    const d1 = new FakeD1({ routes: [] });
    const bucket = new FakeR2();
    const env = makeEnv({
      d1,
      bucket,
      adminBypassActorId: 'admin@example.com',
    });

    let called = 0;
    (env as unknown as Record<string, unknown>).RATE_LIMITER = {
      limit: async () => { called += 1; return { success: false }; },
    } as Env['RATE_LIMITER'];

    const allowed = await checkCatalogRateLimit('203.0.113.7', env);
    expect(called).toBe(0);
    expect(allowed).toBe(true);
  });
});
