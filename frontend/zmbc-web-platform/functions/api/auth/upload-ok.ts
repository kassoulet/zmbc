import { uploadOk } from '../../lib/upload_ok';
import type { Env } from '../../lib/utils';

export async function onRequestPost(context: { request: Request; env: Env }): Promise<Response> {
  return uploadOk(context.request, context.env);
}
