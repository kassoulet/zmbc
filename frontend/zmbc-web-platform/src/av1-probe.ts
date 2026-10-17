/**
 * Is a URL a Matroska file? — the `/player` route's one question,
 * kept in its own module so the route can ask it without pulling the AV1
 * player (and the shared renderer/decoder modules it imports) into the main
 * bundle. Almost every `#/player?url=…` is an `.zmbc`, so the answer is
 * usually "no" and the view is never needed.
 */

/** The EBML magic every Matroska/WebM file starts with. */
const EBML_MAGIC = [0x1a, 0x45, 0xdf, 0xa3];

/**
 * Whether `url` starts with the EBML magic, read from its first four bytes.
 *
 * A `Range` probe rather than a fetch: the answer is in the header, and the AV1
 * player re-reads that same range from the HTTP cache when it opens the file.
 * Any failure — network, CORS, a server that ignores `Range` — answers `false`
 * so the route falls back to the `.zmbc` player and its own error handling,
 * rather than this probe inventing a failure the user cannot act on.
 */
export async function isAv1MatroskaUrl(url: string): Promise<boolean> {
  try {
    const response = await fetch(url, { headers: { Range: "bytes=0-3" } });
    if (!response.ok) return false;
    const head = new Uint8Array(await response.arrayBuffer());
    return head.length >= 4 && EBML_MAGIC.every((byte, i) => head[i] === byte);
  } catch {
    return false;
  }
}
