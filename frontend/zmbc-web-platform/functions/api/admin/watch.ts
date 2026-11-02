import { listWatch } from '../../lib/watch';
import type { Env } from '../../lib/utils';

export async function onRequestGet(context: { request: Request; env: Env }): Promise<Response> {
  return listWatch(context.request, context.env);
}
