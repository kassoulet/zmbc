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
 * duplicated byte-for-byte in zmbc-web-player-simple/src/player.ts and
 * zmbc-web-player/src/watch.ts).
 */
export class AudioPlayer {
  private ctx: AudioContext | null = null;
  private _src: AudioBufferSourceNode | null = null;
  private _cachedBuffer: AudioBuffer | null = null;
  private _cachedKey: string | null = null;

  private ensureCtx(): AudioContext {
    if (!this.ctx) this.ctx = new AudioContext();
    return this.ctx;
  }

  /** Decode and play raw FLAC bytes at the given offset (seconds).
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

    const playBuffer = (ab: AudioBuffer) => {
      // Stop previous source to avoid overlapping.
      if (this._src) {
        try { this._src.stop(); } catch { /* already ended */ }
        this._src = null;
      }
      const src = ctx.createBufferSource();
      src.buffer = ab;
      src.connect(ctx.destination);
      this._src = src;
      src.start(0, offsetSeconds);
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
    this.ctx?.close();
    this.ctx = null;
  }
}
