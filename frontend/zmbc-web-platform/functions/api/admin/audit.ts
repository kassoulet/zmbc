import { listAudit } from '../../lib/admin';
import type { Env } from '../../lib/utils';

export async function onRequestGet(context: { request: Request; env: Env }): Promise<Response> {
  return listAudit(context.request, context.env);
}
