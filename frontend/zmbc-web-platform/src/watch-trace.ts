/**
 * Watch telemetry: one `POST /api/watch` when a video actually starts playing.
 *
 * The event is a trace, not an analytics pipeline: the Worker stamps it with
 * the account (when a session cookie rides along) and the client address, so
 * the operator can answer "who watched this" as well as "how often". The `key`
 * sent is the bucket object key derived from the media URL — the same key the
 * catalogue rows use — because a player can open a direct URL with no catalogue
 * row at all.
 *
 * Best effort by design: a failed report must never surface in the player, and
 * each video is reported at most once per page load however often playback is
 * paused and resumed. Both players (`.zmbc` and AV1) call this.
 */

import { apiBase, objectKeyFromUrl } from "./media-base";

/** Videos already reported in this page load. */
const reported = new Set<string>();

/** Report that playback of `mediaUrl` started. Safe to call repeatedly. */
export function traceWatch(mediaUrl: string): void {
  let key: string;
  try {
    key = objectKeyFromUrl(mediaUrl);
  } catch {
    return; // A URL the browser cannot parse is nothing to report.
  }
  if (reported.has(key)) return;
  reported.add(key);
  void fetch(`${apiBase()}/api/watch`, {
    method: "POST",
    credentials: "include",
    keepalive: true,
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ key }),
  }).catch(() => {
    // Telemetry never breaks playback.
  });
}

/** Forget what was reported. Exported for tests. */
export function resetWatchTrace(): void {
  reported.clear();
}
