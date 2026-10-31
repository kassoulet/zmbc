/**
 * Tunable streaming fetch policy — lets power users trade bandwidth for
 * latency without recompiling.
 *
 * Two knobs (plus the request cap), all optional fields on a plain object:
 *
 *   - `minUndecodedGops`: how many GOP blocks must always be cached or in
 *     flight ahead of the current block. Higher = smoother GOP boundaries
 *     on slow networks (fewer, bigger requests); lower = smaller memory
 *     footprint and faster time-to-first-frame (more, smaller requests).
 *   - `minBatchFetchSize`: the floor (not target) for a single Range
 *     request, in bytes. Higher = fewer requests but more over-fetch on
 *     small-GOP files; lower = tighter requests at the cost of more round
 *     trips. Default 1 MiB.
 *   - `maxBatchFetchBytes`: hard cap on one batch request. Bounds memory
 *     when GOPs are large; small GOPs stop at the floor long before this.
 *
 * Sources, in ascending precedence:
 *   1. Built-in defaults (`DEFAULT_FETCH_POLICY`)
 *   2. Saved user preference (`user-preferences.getFetchPolicy()`)
 *   3. URL query params (`?gops=4&floor=256k&cap=4m`)
 *
 * Every value is run through `normalizeFetchPolicy` before the decoder
 * touches it, so a malformed setting can never crash playback — it clamps
 * to the nearest valid value or falls back to the default.
 */
import { getFetchPolicy } from "./user-preferences";

export interface DecoderFetchPolicy {
  minUndecodedGops?: number;
  minBatchFetchSize?: number;
  maxBatchFetchBytes?: number;
}

export const DEFAULT_FETCH_POLICY: Required<DecoderFetchPolicy> = {
  minUndecodedGops: 2,
  minBatchFetchSize: 1024 * 1024,
  maxBatchFetchBytes: 8 * 1024 * 1024,
};

/** Clamping bounds. `maxBatchFetchBytes` must never dip below the floor, or
 *  a "cap" smaller than the minimum request would make the floor
 *  unreachable; the floor is clamped against the cap for the same reason. */
const MIN_GOPS = 1;
const MAX_GOPS = 16;
const MIN_FLOOR_BYTES = 1024;
const MAX_CAP_BYTES = 64 * 1024 * 1024;

/** Coerce an arbitrary policy into a fully-populated, in-range one. */
export function normalizeFetchPolicy(policy?: DecoderFetchPolicy): Required<DecoderFetchPolicy> {
  const src = policy ?? {};
  let minUndecodedGops = src.minUndecodedGops ?? DEFAULT_FETCH_POLICY.minUndecodedGops;
  let minBatchFetchSize = src.minBatchFetchSize ?? DEFAULT_FETCH_POLICY.minBatchFetchSize;
  let maxBatchFetchBytes = src.maxBatchFetchBytes ?? DEFAULT_FETCH_POLICY.maxBatchFetchBytes;

  if (!Number.isFinite(minUndecodedGops)) minUndecodedGops = DEFAULT_FETCH_POLICY.minUndecodedGops;
  minUndecodedGops = Math.round(Math.min(MAX_GOPS, Math.max(MIN_GOPS, minUndecodedGops)));

  // Floor first, clamped to the global bounds only (not the cap): clamping it
  // against a user-set cap that happens to be below the floor would silently
  // discard their floor intent. The cap is then raised to meet the floor, so
  // a "cap < floor" setting becomes cap = floor rather than floor = cap.
  if (!Number.isFinite(minBatchFetchSize)) minBatchFetchSize = DEFAULT_FETCH_POLICY.minBatchFetchSize;
  minBatchFetchSize = Math.round(Math.min(MAX_CAP_BYTES, Math.max(MIN_FLOOR_BYTES, minBatchFetchSize)));

  if (!Number.isFinite(maxBatchFetchBytes)) maxBatchFetchBytes = DEFAULT_FETCH_POLICY.maxBatchFetchBytes;
  maxBatchFetchBytes = Math.round(Math.min(MAX_CAP_BYTES, Math.max(minBatchFetchSize, maxBatchFetchBytes)));

  return { minUndecodedGops, minBatchFetchSize, maxBatchFetchBytes };
}

/** Parse a byte-size value: plain bytes, or `k`/`m` suffixes ("256k", "1m").
 *  Returns null for anything unparseable. */
function parseSizeParam(raw: string): number | null {
  const m = raw.trim().toLowerCase().match(/^(\d+)([km])?$/);
  if (!m) return null;
  const n = parseInt(m[1], 10);
  if (!Number.isSafeInteger(n) || n <= 0) return null;
  const mult = m[2] === "k" ? 1024 : m[2] === "m" ? 1024 * 1024 : 1;
  return n * mult;
}

/** Extract a partial policy from URL query params (`gops`, `floor`, `cap`).
 *  Absent or malformed params are simply dropped — callers layer the result
 *  over defaults/saved preferences and normalize. */
export function parseFetchPolicyParams(query?: URLSearchParams | null): DecoderFetchPolicy {
  if (!query) return {};
  const out: DecoderFetchPolicy = {};

  const gops = query.get("gops");
  if (gops !== null) {
    const n = parseInt(gops, 10);
    if (Number.isSafeInteger(n) && n >= 1) out.minUndecodedGops = n;
  }

  const floor = query.get("floor");
  if (floor !== null) {
    const n = parseSizeParam(floor);
    if (n !== null) out.minBatchFetchSize = n;
  }

  const cap = query.get("cap");
  if (cap !== null) {
    const n = parseSizeParam(cap);
    if (n !== null) out.maxBatchFetchBytes = n;
  }

  return out;
}

/** Effective policy for a playback session: saved preference overlaid with
 *  URL params (URL wins), normalized into a fully-populated policy. */
export function resolveFetchPolicy(query?: URLSearchParams | null): Required<DecoderFetchPolicy> {
  const saved = getFetchPolicy();
  return normalizeFetchPolicy({ ...saved, ...parseFetchPolicyParams(query) });
}

/**
 * Walk the GOP index from `startIndex`, accumulating exact block byte sizes,
 * and return the LAST block index (inclusive) of the batch this policy
 * spans. The walk stops once the batch is "at floor" — at least
 * `minUndecodedGops` blocks AND at least `minBatchFetchSize` bytes — or
 * when `maxBatchFetchBytes` is reached (the hard cap). This is the exact
 * version of "max(floor, depth × mean-GOP-bytes)": it uses the real per-GOP
 * sizes from the index and honours the cap.
 *
 * Shared by the decoder's batch planner and the remote file's initial-read
 * sizing so the two can never disagree on what a policy spans. `entries`
 * carries per-GOP byte offsets; the last GOP's end is bounded by
 * `frameRegionEnd` (META sits beyond) when known, else `fileSize`.
 */
export function planGopBatchEnd(
  entries: { offset: number }[],
  frameRegionEnd: number,
  fileSize: number,
  policy: Required<DecoderFetchPolicy>,
  startIndex: number,
): number {
  let endIndex = startIndex;
  let accumulatedBytes = 0;
  while (endIndex < entries.length) {
    const blockEnd =
      endIndex + 1 < entries.length
        ? entries[endIndex + 1].offset
        : frameRegionEnd > 0
          ? frameRegionEnd
          : fileSize;
    accumulatedBytes += blockEnd - entries[endIndex].offset;
    const count = endIndex - startIndex + 1;
    const atFloor =
      count >= policy.minUndecodedGops && accumulatedBytes >= policy.minBatchFetchSize;
    if (atFloor || accumulatedBytes >= policy.maxBatchFetchBytes) break;
    endIndex++;
  }
  // Cap endIndex — if the remaining blocks never reach the floor, endIndex
  // may have advanced past the last valid entry.
  if (endIndex >= entries.length) endIndex = entries.length - 1;
  return endIndex;
}

/** Floor and ceiling for the compressed-GOP cache (bytes). */
const GOP_BUFFER_MIN_BYTES = 24 * 1024 * 1024;
const GOP_BUFFER_CEIL_BYTES = 256 * 1024 * 1024;

/**
 * Byte budget for the decoder's compressed-GOP cache, sized from the file.
 *
 * A fixed 24 MiB holds ~24 blocks of a 1 MB-GOP file but less than ONE block
 * of a 50 Mbps file (a 10 s GOP is ~60 MB), so the LRU evicted blocks the
 * prefetch had just fetched. The budget is the depth the pipeline keeps
 * ahead plus the block being played, times the largest GOP in the file,
 * clamped to [24 MiB, 256 MiB] so a pathological index cannot claim the heap.
 * Uses the same exact per-GOP sizes as `planGopBatchEnd`.
 */
export function gopBufferBudget(
  entries: { offset: number }[],
  frameRegionEnd: number,
  fileSize: number,
  policy: Required<DecoderFetchPolicy>,
): number {
  let largest = 0;
  for (let i = 0; i < entries.length; i++) {
    const end =
      i + 1 < entries.length ? entries[i + 1].offset : frameRegionEnd > 0 ? frameRegionEnd : fileSize;
    largest = Math.max(largest, end - entries[i].offset);
  }
  const want = (policy.minUndecodedGops + 1) * largest;
  return Math.min(GOP_BUFFER_CEIL_BYTES, Math.max(GOP_BUFFER_MIN_BYTES, want));
}
