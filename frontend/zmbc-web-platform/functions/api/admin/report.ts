import { adminReport } from '../../lib/report';
import type { Env } from '../../lib/utils';

export async function onRequestGet(context: { request: Request; env: Env }): Promise<Response> {
  return adminReport(context.request, context.env);
}

export async function onRequestPost(context: { request: Request; env: Env }): Promise<Response> {
  return adminReport(context.request, context.env);
}
