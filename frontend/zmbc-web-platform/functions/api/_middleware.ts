// CORS middleware for API routes
import type { Env } from '../../src/media-base';

export async function onRequest(context: { request: Request; env: Env; next: () => Promise<Response> }) {
  const { request, env, next } = context;
  
  // Handle OPTIONS preflight
  if (request.method === 'OPTIONS') {
    return corsResponse(request, env);
  }
  
  const response = await next();
  
  // Add CORS headers to response
  const cors = corsHeaders(request, context.env);
  for (const [k, v] of Object.entries(cors)) {
    response.headers.set(k, v);
  }
  
  return response;
}

function isAllowedOrigin(env: Env, origin: string): boolean {
  const devOrigin = env.DEV_ORIGIN;
  const prodOrigins = [
    'https://lowres.stream',
    'https://lowres-web-staging.pages.dev',
    'https://staging.lowres.stream',
  ];
  
  const allowed = [devOrigin, ...prodOrigins];
  return allowed.includes(origin);
}

function corsHeaders(request: Request, env: Env): Record<string, string> {
  const origin = request.headers.get('Origin');
  if (!origin || !isAllowedOrigin(env, origin)) return {};
  
  return {
    'Access-Control-Allow-Origin': origin,
    'Access-Control-Allow-Credentials': 'true',
    'Access-Control-Allow-Methods': 'GET, POST, PATCH, DELETE, OPTIONS',
    'Access-Control-Allow-Headers': 'Authorization, Content-Type',
    'Access-Control-Max-Age': '86400',
    'Vary': 'Origin',
  };
}

function corsResponse(request: Request, env: Env): Response {
  const headers = corsHeaders(request, env);
  if (Object.keys(headers).length === 0) {
    return new Response(null, { status: 403 });
  }
  return new Response(null, { status: 204, headers });
}
