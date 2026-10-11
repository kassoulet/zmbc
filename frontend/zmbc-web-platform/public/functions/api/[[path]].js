export async function onRequest(context: { request: Request; env: { API_BASE_URL: string } }) {
  const { request, env } = context;
  const apiBase = env.API_BASE_URL;
  
  if (!apiBase) {
    return new Response(JSON.stringify({ error: "API_BASE_URL not configured" }), {
      status: 500,
      headers: { "Content-Type": "application/json" },
    });
  }
  
  const url = new URL(request.url);
  const targetUrl = new URL(url.pathname + url.search, apiBase);
  
  const response = await fetch(targetUrl, {
    method: request.method,
    headers: request.headers,
    body: request.method !== 'GET' && request.method !== 'HEAD' ? request.body : undefined,
    redirect: 'manual',
  });

  const headers = new Headers(response.headers);
  headers.set('Access-Control-Allow-Origin', request.headers.get('Origin') || '*');
  headers.set('Access-Control-Allow-Credentials', 'true');
  
  return new Response(response.body, {
    status: response.status,
    statusText: response.statusText,
    headers,
  });
}