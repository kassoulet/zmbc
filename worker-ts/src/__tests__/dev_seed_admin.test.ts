// The dev-seed script writes a password hash into the local D1 by hand, so it
// must stay byte-compatible with `src/auth.ts` `hashPassword()` — otherwise a
// locally seeded admin could never log in (the failure would only show up as a
// 401 against a running local API). These tests are the guard: they verify the
// script's hash with the Worker's OWN verifier and pin the iteration count, so
// changing PBKDF2 parameters in auth.ts fails here instead of silently
// breaking local dev.

import { describe, it, expect } from 'vitest';
import {
  DEV_ADMIN_DEFAULTS,
  PBKDF2_ITERATIONS as SCRIPT_ITERATIONS,
  devUserId,
  hashPasswordNode,
  seedSql,
} from '../../scripts/dev-seed-admin.mjs';
import { needsRehash, verifyPassword, PBKDF2_ITERATIONS } from '../auth';

describe('dev-seed-admin', () => {
  it('hashes a password the Worker verifier accepts', async () => {
    const hash = hashPasswordNode('devpassword');
    expect(await verifyPassword('devpassword', hash)).toBe(true);
  });

  it('rejects a wrong password against the seeded hash', async () => {
    const hash = hashPasswordNode('devpassword');
    expect(await verifyPassword('not-the-password', hash)).toBe(false);
  });

  it('stays at the current iteration count (no immediate login re-hash)', () => {
    expect(SCRIPT_ITERATIONS).toBe(PBKDF2_ITERATIONS);
    expect(needsRehash(hashPasswordNode('devpassword'))).toBe(false);
  });

  it('writes a hash the verifier can parse (16-byte salt, 32-byte key)', () => {
    const parts = hashPasswordNode('devpassword').split('$');
    expect(parts[0]).toBe('');
    expect(parts[1]).toBe('pbkdf2-sha256');
    expect(parts).toHaveLength(5);
    // base64url without padding: 16 bytes → 22 chars, 32 bytes → 43 chars.
    expect(parts[3]).toHaveLength(22);
    expect(parts[4]).toHaveLength(43);
    expect(parts[3]).toMatch(/^[A-Za-z0-9_-]+$/);
    expect(parts[4]).toMatch(/^[A-Za-z0-9_-]+$/);
  });

  it('derives a stable `u<8 hex>` handle from the email', () => {
    expect(devUserId('dev@lowres.test')).toBe(devUserId('dev@lowres.test'));
    expect(devUserId('dev@lowres.test')).toMatch(/^u[0-9a-f]{8}$/);
    expect(devUserId('dev@lowres.test')).not.toBe(devUserId('other@lowres.test'));
  });

  it('seeds an admin row that a re-seed re-arms in place', () => {
    const sql = seedSql({
      email: DEV_ADMIN_DEFAULTS.email,
      name: DEV_ADMIN_DEFAULTS.name,
      userId: devUserId(DEV_ADMIN_DEFAULTS.email),
      passwordHash: hashPasswordNode('devpassword'),
      now: 1_700_000_000,
    });
    expect(sql).toMatch(/INSERT INTO users/);
    expect(sql).toMatch(/ON CONFLICT\(email\) DO UPDATE SET/);
    expect(sql).toMatch(/admin = 1,/);
    // A quote in an override must not be able to end the literal.
    expect(
      seedSql({
        email: 'a@b.test',
        name: "o'brien",
        userId: 'u00000000',
        passwordHash: 'x',
        now: 1,
      }),
    ).toContain("'o''brien'");
  });
});
