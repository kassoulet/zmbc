#!/usr/bin/env node
/**
 * Seed a known admin account into the LOCAL D1 database `wrangler dev` uses.
 *
 * `wrangler dev` starts the Worker against an empty local SQLite database, so
 * there is nobody to promote and the admin panel (`#/admin`) cannot be opened
 * without a hand-written `wrangler d1 execute --remote` against production.
 * This script applies the migrations to the local database and upserts one
 * account with `admin = 1`, so a fresh local stack is usable immediately.
 *
 *   node scripts/dev-seed-admin.mjs
 *   DEV_ADMIN_PASSWORD=something-else node scripts/dev-seed-admin.mjs
 *   node scripts/dev-seed-admin.mjs --print-sql      # show the SQL, write nothing
 *
 * Environment overrides: DEV_ADMIN_EMAIL, DEV_ADMIN_PASSWORD, DEV_ADMIN_NAME.
 * The defaults are dev-only values on purpose: the local database is a
 * throwaway and none of these credentials exist anywhere else.
 *
 * The hash must be byte-compatible with `src/auth.ts` `hashPassword()`:
 * `$pbkdf2-sha256$<iterations>$<salt b64url>$<hash b64url>` over
 * PBKDF2-HMAC-SHA-256, 16-byte salt, 32-byte key.
 * `src/__tests__/dev_seed_admin.test.ts` verifies the two stay in sync.
 */
import { pbkdf2Sync, randomBytes } from 'node:crypto';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

/** D1 database name — must match `[[d1_databases]] database_name` in wrangler.toml. */
export const D1_DATABASE = 'lowres-stream-metadata';

/** PBKDF2 parameters, mirroring `src/auth.ts`. */
export const PBKDF2_ITERATIONS = 100_000;
const PBKDF2_KEY_LENGTH = 32;
const SALT_BYTES = 16;

/** The account this script creates when nothing overrides it. */
export const DEV_ADMIN_DEFAULTS = {
  email: 'dev@lowres.test',
  /** ≥ MIN_PASSWORD_LENGTH (8) in src/login.ts; obviously not a real secret. */
  password: 'devpassword',
  name: 'dev',
};

/**
 * PBKDF2-SHA-256 password hash in the Worker's stored format.
 *
 * @param {string} password
 * @param {number} [iterations]
 * @param {Buffer} [salt]
 */
export function hashPasswordNode(password, iterations = PBKDF2_ITERATIONS, salt = randomBytes(SALT_BYTES)) {
  const saltBytes = Buffer.isBuffer(salt) ? salt : Buffer.from(salt);
  const hash = pbkdf2Sync(password, saltBytes, iterations, PBKDF2_KEY_LENGTH, 'sha256');
  return `$pbkdf2-sha256$${iterations}$${saltBytes.toString('base64url')}$${hash.toString('base64url')}`;
}

/** FNV-1a 32-bit over UTF-8 bytes, as the SPA's id derivation uses. */
export function fnv1a32(input) {
  let h = 0x811c9dc5;
  for (const byte of new TextEncoder().encode(input)) {
    h ^= byte;
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return h >>> 0;
}

/**
 * Stable `u<8 hex>` handle for the dev account — the same shape
 * `generateUserId()` produces, derived from the email so a re-seed keeps the
 * id (and therefore object keys and URLs) stable.
 */
export function devUserId(email) {
  return 'u' + fnv1a32(email).toString(16).padStart(8, '0');
}

/** Quote a value for a SQL string literal (doubling embedded quotes). */
function sqlString(value) {
  return `'${String(value).replace(/'/g, "''")}'`;
}

/**
 * The upsert that creates the account, or re-arms an existing one (password
 * reset, admin re-granted) without touching its `user_id`, so sessions and
 * keys keep working across restarts.
 */
export function seedSql({ email, name, passwordHash, userId, now = Math.floor(Date.now() / 1000) }) {
  return [
    'INSERT INTO users (user_id, email, name, password_hash, admin, created_at, updated_at, token_version)',
    `VALUES (${sqlString(userId)}, ${sqlString(email)}, ${sqlString(name)}, ${sqlString(passwordHash)}, 1, ${now}, ${now}, 0)`,
    'ON CONFLICT(email) DO UPDATE SET',
    '  name = excluded.name,',
    '  password_hash = excluded.password_hash,',
    '  admin = 1,',
    '  updated_at = excluded.updated_at;',
  ].join('\n');
}

/** worker-ts/ — the directory holding wrangler.toml. */
function packageRoot() {
  return path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
}

/** Run `npx wrangler …` from worker-ts, inheriting stdio. */
function wrangler(args) {
  return spawnSync('npx', ['wrangler', ...args], {
    cwd: packageRoot(),
    stdio: 'inherit',
    shell: process.platform === 'win32',
  });
}

function main(argv) {
  const flags = new Set(argv.slice(2));
  const email = (process.env.DEV_ADMIN_EMAIL || DEV_ADMIN_DEFAULTS.email).toLowerCase().trim();
  const password = process.env.DEV_ADMIN_PASSWORD || DEV_ADMIN_DEFAULTS.password;
  const name = (process.env.DEV_ADMIN_NAME || DEV_ADMIN_DEFAULTS.name).trim();

  if (password.length < 8) {
    console.error('[dev-seed-admin] DEV_ADMIN_PASSWORD must be at least 8 characters (src/login.ts).');
    return 2;
  }

  const sql = seedSql({
    email,
    name,
    userId: devUserId(email),
    passwordHash: hashPasswordNode(password),
  });

  if (flags.has('--print-sql')) {
    console.log(sql);
    return 0;
  }

  // The local database is built by migrations alone (see docs/schema.sql);
  // apply them first so a never-started `wrangler dev` gets a real schema.
  if (!flags.has('--skip-migrations')) {
    const applied = wrangler(['d1', 'migrations', 'apply', D1_DATABASE, '--local']);
    if (applied.status !== 0) {
      console.error(`[dev-seed-admin] could not apply local migrations to ${D1_DATABASE}.`);
      return applied.status ?? 1;
    }
  }

  const written = wrangler(['d1', 'execute', D1_DATABASE, '--local', '--command', sql]);
  if (written.status !== 0) {
    console.error(
      '[dev-seed-admin] could not write the dev admin. If a different account already uses the ' +
        'name, set DEV_ADMIN_NAME (or DEV_ADMIN_EMAIL) and retry.',
    );
    return written.status ?? 1;
  }

  console.log('');
  console.log(`[dev-seed-admin] local admin ready: ${email} / ${password}  (name: ${name})`);
  console.log('[dev-seed-admin] start the API it lives in with:');
  console.log('[dev-seed-admin]   cd worker-ts && npx wrangler dev --var ENVIRONMENT:development');
  return 0;
}

// Run only when executed directly (the test imports the helpers above).
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main(process.argv));
}
