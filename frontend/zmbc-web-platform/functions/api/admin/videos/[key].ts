import { deleteVideo } from '../../../../../src/admin';
import type { Env } from '../../../../../src/media-base';

export async function onRequestDelete(context: { request: Request; env: Env; params: { key: string } }): Promise<Response> {
  return deleteVideo(context.request, context.env, { key: context.params.key });
}
