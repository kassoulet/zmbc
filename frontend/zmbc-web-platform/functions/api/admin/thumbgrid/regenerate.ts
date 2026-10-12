import { regenerateThumbgrid } from '../../../lib/admin';
import type { Env } from '../../../lib/media-base';

export async function onRequestPost(context: { request: Request; env: Env }): Promise<Response> {
  return regenerateThumbgrid(context.request, context.env);
}
