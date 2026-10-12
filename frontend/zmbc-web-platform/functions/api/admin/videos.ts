import { listVideos } from '../../lib/admin';
import type { Env } from '../../lib/media-base';

export async function onRequestGet(context: { request: Request; env: Env }): Promise<Response> {
  return listVideos(context.request, context.env);
}
