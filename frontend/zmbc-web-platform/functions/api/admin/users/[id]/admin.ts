import { toggleAdmin } from '../../../../../src/admin';
import type { Env } from '../../../../../src/media-base';

export async function onRequestPatch(context: { request: Request; env: Env; params: { id: string } }): Promise<Response> {
  return toggleAdmin(context.request, context.env, { id: context.params.id });
}
