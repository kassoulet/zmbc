// Backfill Worker - deploy and call via HTTP
import { Env } from '../src/utils';

export default {
  async fetch(req: Request, env: Env): Promise<Response> {
    const db = env.ZMBC_D1;
    const batchSize = 50;
    const seen = new Set<string>();
    let updated = 0;
    
    while (true) {
      const rows = await db.prepare(
        "SELECT c.object_key, m.title FROM catalog c JOIN catalog_meta m ON m.object_key = c.object_key WHERE c.status IN ('done', 'validated', 'thumbnailed', 'processing') AND (c.short_id IS NULL OR m.id IS NULL) LIMIT ?"
      ).bind(batchSize).all();
      
      if (!rows.results?.length) break;
      
      const newRows = (rows.results as Array<{ object_key: unknown; title: unknown }>).filter(
        (r) => !seen.has(String(r.object_key))
      );
      if (!newRows.length) break;

      const updates = [];
      
      for (const row of newRows) {
        const title = String(row.title);
        const objectKey = String(row.object_key);
        seen.add(objectKey);
        const slug = title.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 48).replace(/-+$/, '') || 'video';
        const metaId = `${slug}-${fnv1a16(objectKey)}`;
        const shortId = crypto.randomUUID().replace(/-/g, '').slice(0, 8);
        
        updates.push(
          db.prepare("UPDATE catalog_meta SET id = ? WHERE object_key = ?").bind(metaId, objectKey),
          db.prepare("UPDATE catalog SET short_id = ? WHERE object_key = ?").bind(shortId, objectKey)
        );
      }
      
      await env.ZMBC_D1.batch(updates);
      updated += newRows.length;
      
      if (rows.results.length < batchSize) break;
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
