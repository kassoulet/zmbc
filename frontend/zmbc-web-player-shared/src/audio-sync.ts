/**
 * Per-frame audio offset math (R.8 lockstep).
 *
 * Returns the time offset (in seconds) into the GOP's FLAC audio stream
 * for frame `frame` relative to the GOP's first frame `gopStart`.
 *
 * Per-frame PCM boundaries are derived from the header's exact rational
 * framerate via floor((n+1)·R) − floor(n·R) — not stored on disk.
 *
 * (§6.11 dedup target — was a private method on `Player` and `WatchApp`
 * in the simple and browse-and-watch players respectively.)
 */
import type { HeaderInfo } from "./decoder";

/** Absolute media-time position, in seconds, of a video frame boundary.
 *
 * This is the same floor-based rational timing used by the Rust encoder and
 * decoder. Keeping it here lets Web Audio schedule GOP sources against one
 * shared clock instead of accumulating rounded per-GOP durations. */
export function audioTimelineSeconds(frame: number, header: HeaderInfo): number {
  if (header.audio_sample_rate === 0 || header.framerate_num === 0) return 0;
  const samples = Math.floor(
    (header.audio_sample_rate * header.framerate_den * frame) / header.framerate_num,
  );
  return samples / header.audio_sample_rate;
}

export function gopAudioOffset(
  frame: number,
  gopStart: number,
  header: HeaderInfo,
): number {
  if (header.audio_sample_rate === 0 || header.framerate_num === 0) return 0;
  const relFrame = frame - gopStart;
  if (relFrame <= 0) return 0;
  // cumulative_samples = floor(sample_rate * framerate_den * n / framerate_num)
  const samples = Math.floor(
    (header.audio_sample_rate * header.framerate_den * relFrame) / header.framerate_num,
  );
  return samples / header.audio_sample_rate;
}
