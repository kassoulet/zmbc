// Backfill Worker - deploy and call via HTTP
import { Env } from '../src/utils';

export default {
  async fetch(req: Request, env: Env): Promise<Response> {
    const db = env.ZMBC_D1;
    const batchSize = 50;
    let offset = 0;
    let updated = 0;
    
    while (true) {
      const rows = await db.prepare(
        "SELECT c.object_key, m.title FROM catalog c JOIN catalog_meta m ON m.object_key = c.object_key WHERE c.status IN ('done', 'validated', 'thumbnailed', 'processing') AND (c.short_id IS NULL OR m.id IS NULL) LIMIT ? OFFSET ?"
      ).bind(50, offset).all();
      
      if (!rows.results?.length) break;
      
      const updates = [];
      
      for (const row of rows.results) {
        const slug = row.title.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 48).replace(/-+$/, '') || 'video';
        const metaId = `${slug}-${fnv1a16(row.object_key)}`;
        const shortId = crypto.randomUUID().replace(/-/g, '').slice(0, 8);
        
        updates.push(
          env.ZMBC_D1.prepare("UPDATE catalog_meta SET id = ? WHERE object_key = ?").bind(`${slug}-${fnv1a16(row.object_key)}`, row.object_key),
          db.prepare("UPDATE catalog SET short_id = ? WHERE object_key = ?").bind(crypto.randomUUID().replace(/-/g, '').slice(0, 8), row.object_key)
        );
      }
      
      await env.ZMBC_D1.batch(updates);
      updated += rows.results.length;
      offset += 50;
      
      if (rows.results.length < 50) break;
    }
    
    return Response.json({ updated });
  }
};

function fnv1a16(input: string): string {
  let h = 0x811c9dc5;
  for (const b of new TextEncoder().encode(input)) {
    h = Math.imul(h ^ b, 0x01000193) >>> 0;
  }
  return (h & 0xffff).toString(16).padStart(4, '0');
}
