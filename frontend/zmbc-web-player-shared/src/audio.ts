/**
 * AudioPlayer — decodes and plays raw FLAC bytes via the Web Audio API.
 *
 * The decoder produces one FLAC blob per GOP block (continuous FLAC
 * stream per the container layout — see docs/FORMAT.md §3). We cache the
 * decoded AudioBuffer keyed by (byteOffset, byteLength) so re-plays of the
 * same GOP are O(1).
 *
 * **GOP-boundary crossfade:** When transitioning between GOP blocks, the
 * old source is faded out over 80 ms while the new source fades in over
 * 20 ms. This masks the silence gap that would otherwise occur at GOP
 * boundaries (the "hic-hup") — the gap is caused by decode latency
 * (fetching + decoding the next GOP block) which causes the old audio to
 * play past its buffer end before the new source starts producing audio.
 *
 * Lives in zmbc-web-player-shared so the simple and browse-and-watch
 * players share a single implementation (§6.11 dedup — was previously
 * duplicated byte-for-byte in zmbc-web-player/src/player.ts and
 * zmbc-web-player/src/watch.ts).
 */
export class AudioPlayer {
  private ctx: AudioContext | null = null;
  private _src: AudioBufferSourceNode | null = null;
  /** Gain node for the currently playing source. Used for crossfade at
   *  GOP boundaries — faded out over CROSSFADE_MS when a new GOP starts,
   *  then disconnected and garbage-collected. */
  private _gain: GainNode | null = null;
  /** Master volume gain node — sits between `_gain` and `ctx.destination`.
   *  Created lazily alongside the AudioContext. Its value is set by the
   *  volume slider (0.0–1.0). Persists across GOP transitions so the user's
   *  volume setting survives source swaps. */
  private _volumeGain: GainNode | null = null;
  /** Current volume level (0.0–1.0). Default 1.0. */
  private _volume: number = 1.0;
  private _cachedBuffer: AudioBuffer | null = null;
  private _cachedKey: string | null = null;
  /** Key of the audio data currently being played (for sequential-playback
   *  optimization — see `play()` docstring). */
  private _playingKey: string | null = null;
  /** `performance.now()` timestamp of the most recent `play()` call. Used
   *  to distinguish sequential playback from seeks within the same GOP. */
  private _lastPlayTime: number = 0;

  /** Duration (seconds) of the crossfade ramp when transitioning between
   *  GOP blocks. The old source is faded out over this duration while the
   *  new source fades in — the overlap masks the decode-latency gap. */
  private static readonly CROSSFADE_MS = 0.08;

  /** Get or create the AudioContext + master volume gain node. */
  private ensureCtx(): AudioContext {
    if (!this.ctx) {
      this.ctx = new AudioContext();
      this._volumeGain = this.ctx.createGain();
      this._volumeGain.gain.value = this._volume;
      this._volumeGain.connect(this.ctx.destination);
    }
    return this.ctx;
  }

  /** Get or create just the master volume gain (no AudioContext creation). */
  private ensureVolumeGain(): GainNode | null {
    if (!this._volumeGain && this.ctx) {
      this._volumeGain = this.ctx.createGain();
      this._volumeGain.gain.value = this._volume;
      this._volumeGain.connect(this.ctx.destination);
    }
    return this._volumeGain;
  }

  /** Get/set the master volume level (0.0 = silent, 1.0 = full). */
  get volume(): number {
    return this._volume;
  }

  set volume(v: number) {
    this._volume = Math.max(0, Math.min(1, v));
    if (this._volumeGain) {
      this._volumeGain.gain.value = this._volume;
    }
  }

  /** Decode and play raw FLAC bytes at the given offset (seconds).
   *
   *  **Sequential-playback optimization:** During frame-by-frame playback
   *  `play()` is called every frame (50-60 fps for typical captures). Each
   *  call would normally stop the previous `AudioBufferSourceNode` and create
   *  a new one — producing 60 stop/start cycles per second, each introducing
   *  an audible pop/click. Instead, when the same audio data is re-requested
   *  within a short time window (< 50 ms), the existing source is left running
   *  because it advances naturally in sync with video frames. The source is
   *  only restarted when the GOP changes (different audio bytes) or when the
   *  caller is seeking within the same GOP (time gap ≥ 50 ms from the last
   *  `play()` call).
   *
   *  **GOP-boundary crossfade:** When transitioning to a new GOP's audio, the
   *  old source is faded out over 80 ms and the new source fades in over 20 ms.
   *  This masks the decode-latency gap that occurs at GOP boundaries.
   *
   *  Caches the decoded AudioBuffer so re-plays of the same GOP are O(1).
   *  Returns immediately; audio plays asynchronously. */
  play(
    flacBytes: Uint8Array,
    offsetSeconds: number = 0,
    opts?: { sequential?: boolean },
  ): void {
    const ctx = this.ensureCtx();
    if (ctx.state === "suspended") {
      ctx.resume(); // fire-and-forget; AudioContext resumes asynchronously
    }

    // Use the byte offset+length as a cheap cache key for this GOP buffer.
    const key = `${flacBytes.byteOffset}:${flacBytes.byteLength}`;
    const useCached = this._cachedKey === key && this._cachedBuffer !== null;
    const now = performance.now();
    const timeSinceLastPlay = now - this._lastPlayTime;
    this._lastPlayTime = now;

    // ── Sequential-playback optimization ──────────────────────────────
    // If we're already playing this exact audio data and the last call was
    // very recent (< 50 ms), we're advancing frame-by-frame — let the
    // existing source continue. Restarting every frame would cause audible
    // pops/clicks from repeated stop/start cycles.
    //
    // For seeks within the same GOP (time gap >= 50 ms), we fall through
    // and restart from the new offset.
    //
    // `opts.sequential` is the caller stating outright that this is the
    // playback loop advancing, not a seek. The 50 ms gap is only ever a
    // *proxy* for that, and it breaks down the moment frames get slow: under
    // heavy CPU throttling every frame takes longer than 50 ms, so every
    // frame was misread as a seek and tore the source down (80 ms fade-out)
    // to start a new one (20 ms fade-in) — one restart per frame, which is
    // what made throttled playback sound broken. When the caller tells us,
    // believe it; the timing heuristic stays as the fallback for callers
    // that don't.
    const sequential = opts?.sequential === true;
    if (
      this._playingKey === key &&
      this._src !== null &&
      (sequential || timeSinceLastPlay < 50)
    ) {
      return;
    }

    // Set the playing key early (before async decodeAudioData) so that
    // subsequent sequential-playback calls within the same GOP detect
    // the match and early-return, preventing redundant async decodes.
    this._playingKey = key;

    const playBuffer = (ab: AudioBuffer) => {
      const crossfadeMs = AudioPlayer.CROSSFADE_MS; // 80 ms
      const fadeInMs = 0.02; // 20 ms — quick fade-in to avoid startup pop
      const ctxNow = ctx.currentTime;

      // ── Crossfade: fade out old source ──────────────────────────────
      // If there's a currently playing source, fade its gain to 0 over
      // crossfadeMs, then stop it. This masks the decode-latency gap
      // that occurs at GOP boundaries ("hic-hup"), and also prevents
      // the abrupt-stop click from stopping a running audio source.
      if (this._src && this._gain) {
        // Capture the current gain value (may be < 1 if a previous fade
        // is still in progress) and ramp to 0.
        this._gain.gain.setValueAtTime(this._gain.gain.value, ctxNow);
        this._gain.gain.linearRampToValueAtTime(0, ctxNow + crossfadeMs);
        try {
          this._src.stop(ctxNow + crossfadeMs + 0.01);
        } catch {
          /* already ended */
        }
      }

      // ── Start new source with fade-in ──────────────────────────────
      // Create a new gain node for the incoming GOP's audio, starting
      // at 0 and ramping to 1 over fadeInMs. The brief fade-in prevents
      // a startup pop/click when the new buffer begins playing.
      const gain = ctx.createGain();
      gain.gain.setValueAtTime(0, ctxNow);
      gain.gain.linearRampToValueAtTime(1, ctxNow + fadeInMs);

      const src = ctx.createBufferSource();
      src.buffer = ab;
      src.connect(gain);
      // Connect through the master volume gain node.
      const volGain = this.ensureVolumeGain();
      if (volGain) {
        gain.connect(volGain);
      } else {
        gain.connect(ctx.destination);
      }
      this._src = src;
      this._gain = gain;
      this._playingKey = key;
      src.start(ctxNow, offsetSeconds);
    };

    if (useCached) {
      playBuffer(this._cachedBuffer!);
      return;
    }

    const buf = flacBytes.buffer.slice(
      flacBytes.byteOffset,
      flacBytes.byteOffset + flacBytes.byteLength,
    ) as ArrayBuffer;
    ctx.decodeAudioData(buf)
      .then((ab) => {
        this._cachedBuffer = ab;
        this._cachedKey = key;
        playBuffer(ab);
      })
      .catch(() => { /* ignore decode errors */ });
  }

  // ── Cache/state introspection (displayed in player details overlay) ──

  /** Whether the AudioContext has been created (i.e. audio has been played). */
  get hasContext(): boolean {
    return this.ctx !== null;
  }

  /** The AudioContext state ("running", "suspended", "closed"), or null if
   *  no context has been created yet. */
  get contextState(): AudioContextState | null {
    return this.ctx?.state ?? null;
  }

  /** Whether a decoded AudioBuffer is cached for the last decoded GOP.
   *  When true, replaying the same GOP audio is O(1) — no FLAC decode. */
  get hasCachedBuffer(): boolean {
    return this._cachedBuffer !== null && this._cachedKey !== null;
  }

  /** Whether an AudioBufferSourceNode is currently active (playing or
   *  scheduled to play). False after close() or when idle. */
  get hasActiveSource(): boolean {
    return this._src !== null;
  }

  /** Duration (seconds) of the cached AudioBuffer, or 0 if none cached.
   *  Represents the length of the most recently decoded GOP's FLAC audio. */
  get cachedBufferDuration(): number {
    return this._cachedBuffer?.duration ?? 0;
  }

  /** Pause audio playback by suspending the AudioContext.
   *
   *  The running `AudioBufferSourceNode` is left in place and the context
   *  keeps its current position, so [`AudioPlayer.resume`] continues from
   *  exactly where playback paused — a mid-GOP pause/resume stays in sync
   *  with the video frame. Without this, pausing the video leaves up to a
   *  full GOP (~10 s at the default 500-frame GOP) of audio playing out.
   *  No-op when the context has never been created (audio never started). */
  pause(): void {
    this.ctx?.suspend();
  }

  /** Resume audio after [`AudioPlayer.pause`]. No-op when there is no
   *  AudioContext. */
  resume(): void {
    this.ctx?.resume();
  }

  close(): void {
    // Disconnect and release the gain node before nulling the source.
    // This prevents a brief pop from a partially-faded source when the
    // player is destroyed mid-playback (e.g. route change).
    if (this._gain) {
      try {
        this._gain.gain.setValueAtTime(0, this.ctx?.currentTime ?? 0);
        this._gain.disconnect();
      } catch {
        /* ignore */
      }
      this._gain = null;
    }
    this._src = null;
    this._gain = null;
    this._volumeGain = null;
    this._cachedBuffer = null;
    this._cachedKey = null;
    this._playingKey = null;
    this.ctx?.close();
    this.ctx = null;
  }
}
