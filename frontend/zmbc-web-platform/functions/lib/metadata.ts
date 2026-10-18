// Descriptive-metadata validation shared by upload-complete and PATCH
// /api/catalog/:key. Without caps, a handful of videos with
// multi-megabyte descriptions made one public catalog page exceed the
// isolate's memory, and PATCH bypassed even the title cap.

import { jsonResponse } from './utils';

/** Request bodies are small JSON objects; anything bigger is refused unread. */
const MAX_BODY_BYTES = 64 * 1024;
const LIST_MAX_ITEMS = 32;
const LIST_ITEM_MAX = 64;

/** Text fields and their max length. Only `description` may hold newlines
 *  and tabs; control characters anywhere else (CR/LF in a title would land
 *  in the digest mail) are refused. */
const TEXT: Record<string, number> = {
  title: 200,
  description: 5000,
  type: 64,
  type_: 64,
  release_date: 32,
  release_party: 200,
  compo: 200,
  group: 200,
  platform: 64,
};
const LISTS = ['tags', 'groups', 'platforms'];

/** The first problem with `body`'s metadata fields, or null when valid.
 *  Absent (undefined/null) fields are fine. */
export function metadataError(body: Record<string, unknown>): string | null {
  for (const [field, max] of Object.entries(TEXT)) {
    const v = body[field];
    if (v === undefined || v === null) continue;
    const controls = field === 'description' ? /[^\P{Cc}\t\n\r]/u : /\p{Cc}/u;
    if (typeof v !== 'string' || v.length > max || controls.test(v)) return `invalid ${field}`;
  }
  for (const field of LISTS) {
    const v = body[field];
    if (v === undefined || v === null) continue;
    if (
      !Array.isArray(v) ||
      v.length > LIST_MAX_ITEMS ||
      v.some((x) => typeof x !== 'string' || x.length > LIST_ITEM_MAX || /\p{Cc}/u.test(x))
    ) {
      return `invalid ${field}`;
    }
  }
  const pouet = body.pouet_id;
  if (pouet !== undefined && pouet !== null && pouet !== '') {
    if (typeof pouet === 'boolean' || (typeof pouet === 'object' && pouet !== null)) {
      return 'invalid pouet_id';
    }
    const n = Number(pouet);
    if (!Number.isInteger(n) || n <= 0 || Number.isNaN(n)) {
      return 'invalid pouet_id';
    }
  }
  for (const field of ['thumbnail_gop', 'thumbnail_keyframe']) {
    const val = body[field];
    if (val !== undefined && val !== null && val !== '') {
      if (typeof val === 'boolean' || (typeof val === 'object' && val !== null)) {
        return `invalid ${field}`;
      }
      const n = Number(val);
      if (!Number.isInteger(n) || n < 0 || !Number.isFinite(n)) {
        return `invalid ${field}`;
      }
    }
  }
  return null;
}

/** Parse a JSON object body of at most MAX_BODY_BYTES, or answer the error. */
export async function readJsonObject<T>(req: Request): Promise<T | Response> {
  const declared = Number(req.headers.get('Content-Length') || 0);
  if (declared > MAX_BODY_BYTES) return jsonResponse(413, { error: 'request body too large' });
  const text = await req.text();
  if (text.length > MAX_BODY_BYTES) return jsonResponse(413, { error: 'request body too large' });
  try {
    const value = JSON.parse(text);
    if (value && typeof value === 'object' && !Array.isArray(value)) return value as T;
  } catch {
    // fall through
  }
  return jsonResponse(400, { error: 'bad request body' });
}
