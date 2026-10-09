/**
 * Per-frame audio offset math (rational-framerate lockstep).
 *
 * Returns the time offset (in seconds) into the GOP's FLAC audio stream
 * for frame `frame` relative to the GOP's first frame `gopStart`.
 *
 * Per-frame PCM boundaries are derived from the header's exact rational
 * framerate via floor((n+1)·R) − floor(n·R) — not stored on disk.
 *
 * (Shared — was a private method on `Player` and `WatchApp`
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

/** Frames of audio/video divergence tolerated before the video is snapped to
 *  the audio clock. Below this the wall clock keeps pacing playback, so
 *  healthy playback is bit-for-bit unchanged; above it the audio clock wins. */
export const MAX_AV_DRIFT_FRAMES = 3;

/**
 * Which frame the video should show, reconciling the wall clock against the
 * audio clock.
 *
 * `AudioPlayer.scheduleGop` slides the timeline epoch forward whenever a GOP
 * arrives after its slot, which keeps the *audio* contiguous but moves the
 * audio clock relative to `performance.now()`. Pacing the video purely off the
 * wall clock therefore turns every decode stall into permanent A/V drift, and
 * the hidden-tab keep-alive — which does follow the audio clock — then yanks
 * the picture backwards when the tab is revealed.
 *
 * Resync is deliberately a *correction*, not a hard slave clock: within
 * `maxDriftFrames` the wall-clock candidate is returned untouched, so normal
 * playback pacing is unaffected and a quantised audio clock cannot introduce
 * judder. Returns `wallTarget` unchanged when there is no audio timeline
 * (`audioPosition === null`, e.g. a silent file), so audio-less playback can
 * never be frozen by this.
 *
 * The result never moves backwards past `currentFrame`: rewinding the picture
 * mid-playback looks far worse than letting the audio pull ahead, and a seek
 * is the only thing that should move the position backwards.
 */
export function resyncFrame(opts: {
  currentFrame: number;
  /** Frame the wall clock wants to show (usually `currentFrame + 1`). */
  wallTarget: number;
  /** `AudioPlayer.mediaPosition`, or null when the timeline is unanchored. */
  audioPosition: number | null;
  framerateNum: number;
  framerateDen: number;
  maxDriftFrames?: number;
}): number {
  const { currentFrame, wallTarget, audioPosition, framerateNum, framerateDen } = opts;
  const maxDrift = opts.maxDriftFrames ?? MAX_AV_DRIFT_FRAMES;
  if (audioPosition === null || framerateDen === 0 || framerateNum === 0) {
    return wallTarget;
  }
  const audioFrame = Math.floor((audioPosition * framerateNum) / framerateDen);
  if (!Number.isFinite(audioFrame) || audioFrame < 0) return wallTarget;
  if (Math.abs(audioFrame - wallTarget) <= maxDrift) return wallTarget;
  return Math.max(currentFrame, audioFrame);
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
