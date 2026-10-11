import { getCatalog } from '../lib/catalog';
import type { Env } from '../lib/media-base';

export async function onRequestGet(context: { request: Request; env: Env }): Promise<Response> {
  return getCatalog(context.request, context.env);
}
