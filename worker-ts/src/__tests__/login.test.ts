// register(): short opaque user ids + unique (case-insensitive) usernames.

import { describe, it, expect, vi, afterEach } from 'vitest';
import { register, generateUserId, DUMMY_HASH } from '../login';
import { verifyPassword, PBKDF2_ITERATIONS } from '../auth';
import { FakeD1, makeEnv, jsonRequest } from './helpers';

const BODY = { email: 'a@example.com', password: 'correct horse battery', name: 'Kassoulet' };

function d1(opts: { nameTaken?: boolean; insert?: (params: unknown[]) => void } = {}) {
  return new FakeD1({
    routes: [
      { match: /FROM users WHERE name = \?1 COLLATE NOCASE/, rows: opts.nameTaken ? [{ 1: 1 }] : [] },
      { match: /FROM users WHERE email = \?1/, rows: [] },
      { match: /^INSERT INTO users/, rows: (p) => (opts.insert?.(p), []) },
    ],
  });
}

const call = (db: FakeD1, body: object = BODY) =>
  register(jsonRequest('/api/auth/register', { token: null, body }), makeEnv({ d1: db }));

describe('register', () => {
  it('issues a short u+8hex id and keeps the username as given', async () => {
    const resp = await call(d1());
    expect(resp.status).toBe(201);
    const { user } = (await resp.json()) as { user: { id: string; name: string } };
    expect(user.id).toMatch(/^u[0-9a-f]{8}$/);
    expect(user.name).toBe('Kassoulet');
  });

  it('refuses a username that is already taken', async () => {
    const resp = await call(d1({ nameTaken: true }));
    expect(resp.status).toBe(409);
    expect(((await resp.json()) as { error: string }).error).toBe('username already taken');
  });

  it('maps a racing duplicate username (unique index) to the same 409', async () => {
    const db = d1({ insert: () => { throw new Error('UNIQUE constraint failed: users.name'); } });
    expect((await call(db)).status).toBe(409);
  });

  it('retries a short-id collision with a fresh id', async () => {
    const tried: unknown[] = [];
    const db = d1({
      insert: (p) => {
        tried.push(p[0]);
        if (tried.length === 1) throw new Error('UNIQUE constraint failed: users.user_id');
      },
    });
    expect((await call(db)).status).toBe(201);
    expect(tried).toHaveLength(2);
  });

  it('rejects one-character and control-character usernames', async () => {
    expect((await call(d1(), { ...BODY, name: 'k' })).status).toBe(400);
    expect((await call(d1(), { ...BODY, name: 'kas\u0007soulet' })).status).toBe(400);
  });

  it('generateUserId is u + 8 lowercase hex', () => {
    for (let i = 0; i < 50; i++) expect(generateUserId()).toMatch(/^u[0-9a-f]{8}$/);
  });
});

describe('S3 anti-enumeration dummy hash', () => {
  afterEach(() => vi.restoreAllMocks());

  it('runs a full-cost PBKDF2 (an undecodable dummy bailed out before it)', async () => {
    const derive = vi.spyOn(crypto.subtle, 'deriveBits');
    expect(await verifyPassword('correct horse battery', DUMMY_HASH)).toBe(false);
    expect(derive).toHaveBeenCalledTimes(1);
    const [params, , bits] = derive.mock.calls[0] as unknown as [{ iterations: number; salt: Uint8Array }, CryptoKey, number];
    expect(params.iterations).toBe(PBKDF2_ITERATIONS);
    expect(params.salt.byteLength).toBe(16);
    expect(bits).toBe(256);
  });

  it('is paid by register for an already-registered email', async () => {
    const derive = vi.spyOn(crypto.subtle, 'deriveBits');
    const db = new FakeD1({
      routes: [
        { match: /FROM users WHERE name = \?1 COLLATE NOCASE/, rows: [] },
        { match: /FROM users WHERE email = \?1/, rows: [{ user_id: 'u00000001' }] },
      ],
    });
    expect((await call(db)).status).toBe(409);
    expect(derive).toHaveBeenCalledTimes(1);
  });
});
