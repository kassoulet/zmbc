export async function onRequest(context: { request: Request }) {
  return new Response(JSON.stringify({ ok: true, path: new URL(context.request.url).pathname }), {
    headers: { "Content-Type": "application/json" },
  });
}