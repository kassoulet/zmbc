import { requireAdmin } from '../lib/admin_auth';
import type { Env } from '../lib/media-base';
import { jsonResponse } from '../lib/utils';

export async function onRequestPost(context: { request: Request; env: Env }): Promise<Response> {
  const admin = await requireAdmin(context.env, context.request);
  if (!admin) {
    return new Response(JSON.stringify({ error: 'admin required' }), { status: 403 });
  }
  return new Response(JSON.stringify({ error: 'processing moved to /api/upload-complete' }), { 
    status: 501, 
    headers: { 'Content-Type': 'application/json' }
  });
}
