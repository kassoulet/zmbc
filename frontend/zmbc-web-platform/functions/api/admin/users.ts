import { listUsers } from '../../lib/admin';
import type { Env } from '../../lib/media-base';

export async function onRequestGet(context: { request: Request; env: Env }): Promise<Response> {
  return listUsers(context.request, context.env);
}
