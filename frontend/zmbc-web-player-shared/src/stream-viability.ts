/**
 * Can this link stream the file? — the decision both players take from their
 * first read, kept out of `decoder.ts` so the AV1 engine does not pull the
 * ZMBV decoder (and its wasm glue) into its bundle just for one comparison.
 */

/** Headroom over the file's average bitrate a link needs before range
 *  streaming is judged viable: a link running at exactly the bitrate plays
 *  from a drying buffer and stalls at the first jitter. */
export const STREAM_SPEED_MARGIN = 1.3;

/** A first chunk that arrived faster than this says nothing about the link's
 *  sustainable rate — it is a warm-cache burst, not a measurement. */
export const MIN_SPEED_SAMPLE_MS = 150;

/**
 * Whether a first-chunk transfer shows the link can keep up with the file.
 *
 * Compares the measured rate with the file's average bitrate (size / runtime)
 * plus `STREAM_SPEED_MARGIN`. Unknown inputs answer true: playback must not
 * switch modes on a measurement it does not have. A chunk that is the whole
 * file also answers true — there is nothing left to stream.
 */
export function canStreamFromSample(
  chunkBytes: number,
  chunkMs: number,
  fileBytes: number,
  durationSecs: number,
): boolean {
  if (chunkBytes <= 0 || chunkMs <= 0) return true;
  if (fileBytes <= 0 || durationSecs <= 0) return true;
  if (chunkBytes >= fileBytes) return true;
  if (chunkMs < MIN_SPEED_SAMPLE_MS) return true;
  const measuredBps = (chunkBytes * 1000) / chunkMs;
  const requiredBps = fileBytes / durationSecs;
  return measuredBps >= requiredBps * STREAM_SPEED_MARGIN;
}
