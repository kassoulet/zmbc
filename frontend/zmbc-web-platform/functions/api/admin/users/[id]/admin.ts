import { toggleAdmin } from '../../../../lib/admin';
import type { Env } from '../../../../lib/media-base';

export async function onRequestPatch(context: { request: Request; env: Env; params: { id: string } }): Promise<Response> {
  return toggleAdmin(context.request, context.env, { id: context.params.id });
}
