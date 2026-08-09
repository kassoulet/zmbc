/**
 * Lightweight network-fetch telemetry for the web player.
 *
 * Every HTTP read the player makes — the video data itself (range
 * requests into `.zmbc` files), the initial 1 MiB open, size probes,
 * HEAD checks, and the catalog / meta-sidecar / thumbgrid probes — is
 * reported to the console as it happens, together with the byte range,
 * the bytes received and a running per-session total. That makes a
 * session's network behaviour (request count and transferred volume)
 * auditable against prediction: if the player issues "too many" or
 * "too much" traffic, the trace shows exactly which requests, to what
 * ranges, and how the cumulative volume grows.
 *
 * Cache hits are NOT network fetches, so they are reported at `debug`
 * level (collapsed in default DevTools) and counted separately — they
 * never inflate the request count or the volume total, both of which
 * are strictly network-only. They exist to prove a read that should
 * have been free was free, and to explain why the request count is
 * *lower* than the GOP count.
 *
 * ## Control
 *
 * - Enabled automatically in browsers; **inert in Node** (vitest
 *   runs with `@vitest-environment node`, so test output stays clean).
 * - Disable with `window.__zmbcFetchTraceDisabled = true` before a
 *   load, or add `?no-fetch-trace` to the page URL.
 * - `window.__zmbcFetchTrace()` prints the current session summary on
 *   demand — the fetch mirror of `__zmbcAudioTrace()`.
 */

export interface FetchTraceEntry {
  /** What kind of fetch: `video-range`, `video-cache`, `initial`,
   *  `probe`, `head`, `full`, `manifest`, `meta`, `thumb-probe`. */
  kind: string;
  url: string;
  rangeStart?: number;
  rangeEnd?: number;
  /** Bytes received on the wire. Omitted when the body is not read
   *  (HEAD probes) or already consumed (JSON fetches); those count
   *  toward the request total but not the volume total. */
  bytes?: number;
  status?: number;
  fromCache?: boolean;
  error?: string;
}

declare global {
  interface Window {
    __zmbcFetchTrace?: () => void;
    __zmbcFetchTraceDisabled?: boolean;
  }
}

/** Whether the trace is live: browser only, and killable via the
 *  `__zmbcFetchTraceDisabled` flag or the `no-fetch-trace` URL query. */
function traceEnabled(): boolean {
  if (typeof window === "undefined") return false;
  if (window.__zmbcFetchTraceDisabled === true) return false;
  if (
    typeof window.location !== "undefined" &&
    new URLSearchParams(window.location.search).has("no-fetch-trace")
  ) {
    return false;
  }
  return true;
}

/** Human label for the current session (the loaded video URL). */
let _label = "";
/** Network requests only — cache-served reads never count here, so the
 *  headline "requests" and "volume" figures are exactly what crossed
 *  the wire (the metric the user wants to audit). */
let _requests = 0;
let _bytes = 0;
/** Cache-served reads and the bytes they supplied (tracked separately,
 *  shown in the per-kind breakdown and the summary footnote). */
let _cacheHits = 0;
let _cacheBytes = 0;
let _summarized = false;
const _perKind = new Map<string, { requests: number; bytes: number }>();

function fmtBytes(n: number): string {
  if (n < 1024) return `${n}B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(0)} KiB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MiB`;
}

/** Compact URL for a log line: no scheme, no query/hash, truncated. */
function fmtUrl(u: string): string {
  const cleaned = u.replace(/^https?:\/\//, "").split("#")[0].split("?")[0];
  return cleaned.length > 72 ? `${cleaned.slice(0, 69)}…` : cleaned;
}

/** Start a fresh trace session (called when a decoder begins a load). */
export function traceReset(label = ""): void {
  _label = label;
  _requests = 0;
  _bytes = 0;
  _cacheHits = 0;
  _cacheBytes = 0;
  _summarized = false;
  _perKind.clear();
}

/** Record one fetch (or one cache-served read) and log it to the console. */
export function traceFetch(entry: FetchTraceEntry): void {
  if (!traceEnabled()) return;
  // Cache-served reads are counted apart from network requests: they must
  // not inflate the request count or the volume total the user audits.
  if (entry.fromCache) {
    _cacheHits++;
    if (entry.bytes !== undefined) _cacheBytes += entry.bytes;
  } else {
    _requests++;
    if (entry.bytes !== undefined) _bytes += entry.bytes;
  }
  const rec = _perKind.get(entry.kind) ?? { requests: 0, bytes: 0 };
  rec.requests++;
  if (entry.bytes !== undefined) rec.bytes += entry.bytes;
  _perKind.set(entry.kind, rec);

  const range =
    entry.rangeStart !== undefined
      ? entry.rangeEnd !== undefined
        ? `bytes=${entry.rangeStart}-${entry.rangeEnd}`
        : `bytes=${entry.rangeStart}-`
      : "";
  const body = entry.bytes !== undefined ? fmtBytes(entry.bytes) : "?";
  const status = entry.status !== undefined ? ` HTTP ${entry.status}` : "";
  const err = entry.error ? ` ✗ ${entry.error}` : "";
  const run = `#${_requests} · ${fmtBytes(_bytes)} · ${_cacheHits} cache-hit${_cacheHits === 1 ? "" : "s"}`;

  if (entry.fromCache) {
    // eslint-disable-next-line no-console
    console.debug(
      `[zm-fetch] ${entry.kind} ${range} → served from cache (${body}) ${fmtUrl(entry.url)} | ${run}`,
    );
  } else {
    // eslint-disable-next-line no-console
    console.log(
      `[zm-fetch] ${entry.kind} ${range} → ${body}${status}${err} ${fmtUrl(entry.url)} | ${run}`,
    );
  }
}

/** Print the session summary (request count, volume, per-kind breakdown).
 *  Prints once per session — after `traceReset`, or never when idle. */
export function traceSummary(): void {
  if (!traceEnabled() || _summarized || _requests === 0) return;
  _summarized = true;
  const kinds = [..._perKind.entries()]
    .map(([kind, rec]) => `${kind} ${rec.requests}×${rec.bytes > 0 ? fmtBytes(rec.bytes) : "?"}`)
    .join(", ");
  const cacheNote =
    _cacheHits > 0 ? ` · ${_cacheHits} cache hits (${fmtBytes(_cacheBytes)} saved)` : "";
  // eslint-disable-next-line no-console
  console.info(
    `[zm-fetch] SUMMARY ${_label ? `(${fmtUrl(_label)})` : ""}: ` +
      `${_requests} requests · ${fmtBytes(_bytes)}${cacheNote} — ${kinds}`,
  );
}

/** Install the `__zmbcFetchTrace()` console hook (mirror of the audio
 *  trace hook). Returns a disposer the caller detaches on view destroy. */
export function installFetchTraceHook(): () => void {
  if (typeof window === "undefined") return () => {};
  const previous = window.__zmbcFetchTrace;
  window.__zmbcFetchTrace = () => {
    traceSummary();
  };
  return () => {
    window.__zmbcFetchTrace = previous;
  };
}
