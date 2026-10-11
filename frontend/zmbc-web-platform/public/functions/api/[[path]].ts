export async function onRequest(context: { request: Request; env: { API_BASE_URL: string } }) {
  const { request, env } = context;
  const url = new URL(request.url);
  const targetUrl = new URL(url.pathname + url.search, env.API_BASE_URL);
  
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