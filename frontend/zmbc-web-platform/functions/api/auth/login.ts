import { login } from '../../lib/login';
import type { Env } from '../../lib/utils';

export async function onRequestPost(context: { request: Request; env: Env }): Promise<Response> {
  return login(context.request, context.env);
}
