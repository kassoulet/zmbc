// Backfill short_id and catalog_meta.id for existing catalog entries
// Run with: npx tsx scripts/backfill_short_id.ts [--dry-run]

import { execSync } from 'node:child_process';
import { writeFileSync, unlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

function fnv1a16(input: string): string {
  let h = 0x811c9dc5;
  for (const b of new TextEncoder().encode(input)) {
    h = Math.imul(h ^ b, 0x01000193) >>> 0;
  }
  return (h & 0xffff).toString(16).padStart(4, '0');
}

function escapeSql(str: string): string {
  return str.replace(/'/g, "''");
}

async function main() {
  const isDryRun = process.argv.includes('--dry-run');
  console.log(`Running backfill${isDryRun ? ' (dry-run)' : ''}...`);

  const selectQuery =
    "SELECT c.object_key, m.title, c.short_id, m.id FROM catalog c JOIN catalog_meta m ON m.object_key = c.object_key WHERE c.status IN ('done', 'validated', 'thumbnailed', 'processing') AND (c.short_id IS NULL OR m.id IS NULL)";

  const raw = execSync(
    `npx wrangler d1 execute lowres-stream-metadata --remote --json --command="${selectQuery}"`,
    { cwd: 'worker-ts' }
  ).toString();

  const parsed = JSON.parse(raw);
  const rows: Array<{ object_key: string; title: string; short_id: string | null; id: string | null }> =
    parsed[0]?.results || [];

  console.log(`Found ${rows.length} rows to backfill.`);
  if (!rows.length) {
    console.log('No rows need backfilling.');
    return;
  }

  const sqlStatements: string[] = [];

  for (const row of rows) {
    const title = String(row.title);
    const objectKey = String(row.object_key);
    const slug =
      title
        .toLowerCase()
        .replace(/[^a-z0-9]+/g, '-')
        .replace(/^-+|-+$/g, '')
        .slice(0, 48)
        .replace(/-+$/, '') || 'video';
    const metaId = row.id || `${slug}-${fnv1a16(objectKey)}`;
    const shortId = row.short_id || crypto.randomUUID().replace(/-/g, '').slice(0, 8);

    console.log(`- ${objectKey}: slug_id="${metaId}", short_id="${shortId}"`);

    sqlStatements.push(
      `UPDATE catalog_meta SET id = '${escapeSql(metaId)}' WHERE object_key = '${escapeSql(objectKey)}';`,
      `UPDATE catalog SET short_id = '${escapeSql(shortId)}' WHERE object_key = '${escapeSql(objectKey)}';`
    );
  }

  if (isDryRun) {
    console.log('\nDry run complete. No changes made.');
    return;
  }

  const tempSqlFile = join(process.cwd(), '.backfill_temp.sql');
  try {
    writeFileSync(tempSqlFile, sqlStatements.join('\n'));
    console.log(`\nExecuting ${sqlStatements.length} updates against remote D1...`);
    execSync(
      `npx wrangler d1 execute lowres-stream-metadata --remote --file="${tempSqlFile}" --yes`,
      { cwd: 'worker-ts', stdio: 'inherit' }
    );
    console.log('\nBackfill execution completed successfully!');
  } finally {
    try {
      unlinkSync(tempSqlFile);
    } catch {}
  }

  // Verify
  const verifyRaw = execSync(
    `npx wrangler d1 execute lowres-stream-metadata --remote --json --command="${selectQuery}"`,
    { cwd: 'worker-ts' }
  ).toString();
  const remaining = JSON.parse(verifyRaw)[0]?.results?.length || 0;
  console.log(`Verification: ${remaining} rows remaining needing backfill.`);
}

main().catch((err) => {
  console.error('Backfill failed:', err);
  process.exit(1);
});