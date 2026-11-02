import { recordWatch } from '../lib/watch';
import type { Env } from '../lib/utils';

export async function onRequestPost(context: { request: Request; env: Env }): Promise<Response> {
  return recordWatch(context.request, context.env);
}
