import { deleteVideo } from '../../../lib/admin';
import type { Env } from '../../../lib/utils';

export async function onRequestDelete(context: { request: Request; env: Env; params: { key: string } }): Promise<Response> {
  return deleteVideo(context.request, context.env, { key: context.params.key });
}
