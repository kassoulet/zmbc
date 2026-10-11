import { presignUpload } from '../lib/presign';
import type { Env } from '../lib/media-base';

export async function onRequestPost(context: { request: Request; env: Env }): Promise<Response> {
  return presignUpload(context.request, context.env);
}
