/**
 * Progress → estimated time remaining, for the upload page's progress line.
 *
 * Encoding and uploading both report a fraction only, and the rate a phase
 * reaches is nothing like its startup rate (a transcode's first GOP includes
 * WASM compilation, an upload's first second is TCP slow start). So the
 * estimate is driven by a smoothed rate rather than first-sample maths, and
 * a phase that restarts its fraction (encode 100% → upload 5%) resets the
 * window instead of subtracting the two.
 */

/** Human-readable duration: "8s", "1m 20s", "2h 05m". */
export function formatEta(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "?";
  const total = Math.max(0, Math.round(seconds));
  if (total < 60) return `${total}s`;
  const minutes = Math.floor(total / 60);
  if (minutes < 60) return `${minutes}m ${String(total % 60).padStart(2, "0")}s`;
  const hours = Math.floor(minutes / 60);
  return `${hours}h ${String(minutes % 60).padStart(2, "0")}m`;
}

/** Samples closer together than this describe the same render turn, not the
 *  rate (`postMessage` progress arrives in bursts). */
const MIN_SAMPLE_INTERVAL_MS = 200;

/** No estimate before this much of the phase has been observed: a rate taken
 *  from the first 200 ms of a transcode would be wildly wrong. */
const MIN_WARMUP_MS = 1000;

/** Weight of a new sample; the rest is history, so the estimate drifts with
 *  the real rate instead of oscillating with it. */
const SMOOTHING = 0.2;

/** An estimate longer than this is not information — show nothing. */
const MAX_ETA_SECS = 24 * 60 * 60;

export class EtaTracker {
  private startMs: number | null = null;
  private lastMs = 0;
  private lastFraction = 0;
  /** Smoothed rate, in fraction of the phase per second. */
  private rate: number | null = null;
  private etaSecs: number | null = null;
  private done = false;

  constructor(private readonly now: () => number = () => Date.now()) {}

  /** Start a new phase (a new encode, or encode → upload). */
  reset(): void {
    this.startMs = null;
    this.lastMs = 0;
    this.lastFraction = 0;
    this.rate = null;
    this.etaSecs = null;
    this.done = false;
  }

  /** Feed the current fraction (0–1); returns seconds remaining, or null
   *  while the rate is still unknown. */
  update(fraction: number): number | null {
    const f = Number.isFinite(fraction) ? Math.min(1, Math.max(0, fraction)) : 0;
    const now = this.now();

    if (f >= 1) {
      this.done = true;
      this.etaSecs = 0;
      this.lastMs = now;
      this.lastFraction = 1;
      return 0;
    }
    if (this.done) {
      // Back below 100%: this is a different phase, not a step backwards.
      this.reset();
      this.startMs = now;
      this.lastMs = now;
      this.lastFraction = f;
      return null;
    }
    if (this.startMs === null) {
      this.startMs = now;
      this.lastMs = now;
      this.lastFraction = f;
      return null;
    }
    if (f + 1e-9 < this.lastFraction) {
      // Fraction restarted without a reset() — treat it as a new window.
      this.lastMs = now;
      this.lastFraction = f;
      this.rate = null;
      this.etaSecs = null;
      return null;
    }

    const dtSecs = (now - this.lastMs) / 1000;
    if (dtSecs * 1000 < MIN_SAMPLE_INTERVAL_MS || f <= this.lastFraction) {
      return this.etaSecs;
    }

    const instant = (f - this.lastFraction) / dtSecs;
    this.rate = this.rate === null ? instant : this.rate * (1 - SMOOTHING) + instant * SMOOTHING;
    this.lastMs = now;
    this.lastFraction = f;

    if (now - this.startMs < MIN_WARMUP_MS) return this.etaSecs;
    if (!(this.rate > 0)) return this.etaSecs;

    const remaining = (1 - f) / this.rate;
    this.etaSecs = remaining > MAX_ETA_SECS ? null : remaining;
    return this.etaSecs;
  }

  /** `"~1m 20s left"`, or null when there is nothing honest to say. */
  text(fraction: number): string | null {
    const eta = this.update(fraction);
    if (eta === null) return null;
    if (eta <= 2) return "almost done";
    return `~${formatEta(eta)} left`;
  }
}
