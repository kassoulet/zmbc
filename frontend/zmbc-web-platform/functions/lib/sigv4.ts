// AWS SigV4 primitives, shared by the presigned-URL path (`presign.ts`) and
// the S3 object store (`s3.ts`). WebCrypto only — no node built-ins.

const utf8 = new TextEncoder();

export async function hmacSHA256(
  key: Uint8Array,
  data: Uint8Array | string
): Promise<Uint8Array> {
  const cryptoKey = await crypto.subtle.importKey(
    'raw',
    key as unknown as ArrayBuffer,
    { name: 'HMAC', hash: 'SHA-256' },
    false,
    ['sign']
  );
  const bytes = typeof data === 'string' ? utf8.encode(data) : data;
  const sig = await crypto.subtle.sign('HMAC', cryptoKey, bytes as unknown as ArrayBuffer);
  return new Uint8Array(sig);
}

export function hexEncode(bytes: Uint8Array): string {
  return Array.from(bytes)
    .map((b) => b.toString(16).padStart(2, '0'))
    .join('');
}

export async function sha256Hex(data: string): Promise<string> {
  const digest = await crypto.subtle.digest('SHA-256', utf8.encode(data));
  return hexEncode(new Uint8Array(digest));
}

/** `20261025T093000Z` and its `20261025` date, as SigV4 wants them. */
export function amzDates(now: Date): { datetime: string; date: string } {
  const datetime = now.toISOString().replace(/[-:]/g, '').slice(0, 15) + 'Z';
  return { datetime, date: datetime.slice(0, 8) };
}

/** The derived signing key for one date/region/service, or null if any part
 *  of the scope is missing (never sign with an empty secret). */
export async function signingKey(
  secretKey: string,
  date: string,
  region: string,
  service = 's3'
): Promise<Uint8Array> {
  const kDate = await hmacSHA256(utf8.encode(`AWS4${secretKey}`), date);
  const kRegion = await hmacSHA256(kDate, region);
  const kService = await hmacSHA256(kRegion, service);
  return hmacSHA256(kService, 'aws4_request');
}

export function authorizationHeader(
  accessKey: string,
  scope: string,
  signedHeaders: string[],
  signature: string
): string {
  return (
    `AWS4-HMAC-SHA256 Credential=${accessKey}/${scope}, ` +
    `SignedHeaders=${signedHeaders.join(';')}, Signature=${signature}`
  );
}
