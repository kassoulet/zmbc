import { me } from '../../lib/login';
import type { Env } from '../../lib/utils';

export async function onRequestGet(context: { request: Request; env: Env }): Promise<Response> {
  return me(context.request, context.env);
}
