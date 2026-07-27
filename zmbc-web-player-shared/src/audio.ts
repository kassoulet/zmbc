/**
 * AudioPlayer — decodes and plays raw FLAC bytes via the Web Audio API.
 *
 * The decoder produces one FLAC blob per GOP block (continuous FLAC
 * stream per the container layout — see docs/FORMAT.md §3). We cache the
 * decoded AudioBuffer keyed by (byteOffset, byteLength) so re-plays of the
 * same GOP are O(1).
 *
 * Lives in zmbc-web-player-shared so the simple and browse-and-watch
 * players share a single implementation (§6.11 dedup — was previously
 * duplicated byte-for-byte in zmbc-web-player/src/player.ts and
 * zmbc-web-player/src/watch.ts).
 */
export class AudioPlayer {
  private ctx: AudioContext | null = null;
  private _src: AudioBufferSourceNode | null = null;
  private _cachedBuffer: AudioBuffer | null = null;
  private _cachedKey: string | null = null;
  /** Key of the audio data currently being played (for sequential-playback
   *  optimization — see `play()` docstring). */
  private _playingKey: string | null = null;
  /** `performance.now()` timestamp of the most recent `play()` call. Used
   *  to distinguish sequential playback from seeks within the same GOP. */
  private _lastPlayTime: number = 0;

  private ensureCtx(): AudioContext {
    if (!this.ctx) this.ctx = new AudioContext();
    return this.ctx;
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
   *  Caches the decoded AudioBuffer so re-plays of the same GOP are O(1).
   *  Returns immediately; audio plays asynchronously. */
  play(flacBytes: Uint8Array, offsetSeconds: number = 0): void {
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
    if (this._playingKey === key && this._src !== null && timeSinceLastPlay < 50) {
      return;
    }

    // Set the playing key early (before async decodeAudioData) so that
    // subsequent sequential-playback calls within the same GOP detect
    // the match and early-return, preventing redundant async decodes.
    this._playingKey = key;

    const playBuffer = (ab: AudioBuffer) => {
      // ── GOP-boundary transition ──────────────────────────────────
      // Schedule the OLD source to stop 10 ms in the future and start
      // the NEW source at the same audio-clock time.  The brief overlap
      // masks both the abrupt-stop click AND the dead-air gap that
      // would otherwise occur at GOP boundaries (the "hic-hup").
      const now = ctx.currentTime;
      const oldSrc = this._src;
      if (oldSrc) {
        try { oldSrc.stop(now + 0.01); } catch { /* already ended */ }
      }
      const src = ctx.createBufferSource();
      src.buffer = ab;
      src.connect(ctx.destination);
      this._src = src;
      this._playingKey = key;
      src.start(now, offsetSeconds);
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

  close(): void {
    this._src = null;
    this._cachedBuffer = null;
    this._cachedKey = null;
    this._playingKey = null;
    this.ctx?.close();
    this.ctx = null;
  }
}
