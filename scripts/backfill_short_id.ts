// Backfill short_id for existing catalog entries
// Run with: npx wrangler d1 execute lowres-stream-metadata --remote --command="..." 
// or as a Worker script

// Simple FNV-1a hash → base62 encoded short_id
function generateShortId(input: string): string {
  let hash = 0x811c9dc5; // FNV offset basis
  for (let i = 0; i < input.length; i++) {
    hash ^= input.charCodeAt(i);
    hash = (hash * 0x100000001) >>> 0; // FNV prime
  }
  // Convert to base62 (8 chars)
  const base62 = '0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz';
  let id = '';
  let n = hash;
  for (let i = 0; i < 8; i++) {
    id = base62[n % 62] + id;
    n = Math.floor(n / 62);
  }
  return id.toLowerCase();
}

// For local testing with sqlite3 CLI:
// sqlite3 catalog.db "SELECT object_key FROM catalog WHERE short_id IS NULL"
// Then update each row

// As a Worker script (deploy and call via HTTP):
/*
export default {
  async fetch(req: Request, env: { ZMBC_D1: D1Database }): Promise<Response> {
    const batchSize = 100;
    let offset = 0;
    let updated = 0;
    
    while (true) {
      const rows = await env.ZMBC_D1.prepare(
        "SELECT object_key FROM catalog WHERE short_id IS NULL OR short_id = '' LIMIT ? OFFSET ?"
      ).bind(batchSize, offset).all();
      
      if (!rows.results?.length) break;
      
      const updates = rows.results.map((row: any) => {
        const shortId = generateShortId(row.object_key);
        return env.ZMBC_D1.prepare("UPDATE catalog SET short_id = ? WHERE object_key = ?")
          .bind(shortId, row.object_key);
      });
      
      await env.ZMBC_D1.batch(updates);
      updated += rows.results.length;
      offset += batchSize;
      
      if (rows.results.length < batchSize) break;
    }
    
    return Response.json({ updated });
  }
};
*/