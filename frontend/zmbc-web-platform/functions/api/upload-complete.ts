import { uploadComplete } from '../lib/upload_complete';
import type { Env } from '../lib/media-base';

export async function onRequestPost(context: { request: Request; env: Env }): Promise<Response> {
  return uploadComplete(context.request, context.env);
}
