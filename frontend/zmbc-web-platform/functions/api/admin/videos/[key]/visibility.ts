import { updateVideoVisibility } from '../../../../lib/admin';
import type { Env } from '../../../../lib/media-base';

export async function onRequestPatch(context: { request: Request; env: Env; params: { key: string } }): Promise<Response> {
  return updateVideoVisibility(context.request, context.env, { key: context.params.key });
}
