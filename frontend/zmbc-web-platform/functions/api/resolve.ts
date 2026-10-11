import { resolveShortId } from '../lib/admin';
import type { Env } from '../lib/media-base';

export async function onRequestGet(context: { request: Request; env: Env }): Promise<Response> {
  return resolveShortId(context.request, context.env);
}
