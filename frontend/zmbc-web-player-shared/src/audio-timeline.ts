/**
 * `AudioTimeline` — the audio-playback layer both player views share.
 *
 * Owns the Web Audio timeline (`AudioPlayer`), the pending-PCM queue, the
 * startup audio gate, and the hidden-tab keep-alive. This was duplicated
 * near-verbatim between `zmbc-web-platform/src/watch.ts` and
 * `.../simple-player.ts` — 8 methods byte-identical and several more at
 * 84–99 % similarity — so every audio fix had to land twice, and the copies
 * had already drifted. See `OPUS-REVIEW.md` R1.
 *
 * ## What stays in the view
 *
 * Frame *rendering* and its serialisation. The two views serialise `showFrame`
 * differently — `watch.ts` guards with a `_decodingFrame` flag, `simple-player`
 * chains onto a `pendingShowFrame` promise — and silently merging those is how
 * you get a re-entrancy bug neither player had. So this class never calls
 * `showFrame`: [`AudioTimeline.backgroundTick`] returns the frame it wants
 * shown and the host advances using whatever mechanism it already has.
 *
 * The rAF play loop, seeking, EOF/playlist behaviour and the details overlay
 * also stay in the views — those are the parts that legitimately differ.
 */
import { AudioPlayer } from "./audio";
import type { Decoder, HeaderInfo } from "./decoder";

/** One GOP of decoded PCM waiting to be placed on the timeline. */
export interface PendingPcm {
  bytes: Uint8Array;
  startFrame: number;
  sampleRate: number;
  channels: number;
}

/** What `AudioTimeline` needs from the view that owns it. */
export interface AudioTimelineHost {
  readonly decoder: Decoder;
  /** Null until a file is loaded. */
  readonly header: HeaderInfo | null;
  /** The frame currently on screen. */
  readonly currentFrame: number;
  /** Whether the transport is playing (not paused, not stopped). */
  readonly playing: boolean;
  /** Resume frame advancement after the startup gate releases. */
  resumePlayLoop(): void;
  /** Advance the picture to `frame` during the hidden-tab keep-alive. The host
   *  owns serialisation — `watch.ts` guards with `_decodingFrame`,
   *  `simple-player.ts` chains onto `pendingShowFrame` — so this class never
   *  calls `showFrame` itself and cannot impose one mechanism on the other. */
  requestFrame(frame: number): void;
}

export class AudioTimeline {
  /** The shared Web Audio timeline. Exposed because views wire it to the
   *  volume slider, the details overlay and their own pause/resume paths. */
  readonly audio = new AudioPlayer();

  /** PCM GOPs decoded before playback could place them, drained on start. */
  private _pending = new Map<number, PendingPcm>();

  /** While true the view must hold the current frame: advancing ahead of the
   *  sound would let the timeline anchor skip the start of the new position. */
  private _waitingForAudio = false;
  private _gateTimer: ReturnType<typeof setTimeout> | null = null;
  private _bgTimer: ReturnType<typeof setInterval> | null = null;

  /** How long to wait for the first GOP's audio before starting without it, so
   *  a silent or undecodable track can never freeze playback. */
  static readonly AUDIO_START_GATE_MS = 4000;

  /** Hidden-tab keep-alive interval. Browsers clamp background timers to
   *  ~1/s anyway, which is plenty — one tick re-crosses a whole GOP. */
  static readonly BG_KEEPALIVE_MS = 500;

  constructor(private readonly host: AudioTimelineHost) {}

  // ── Startup gate ──────────────────────────────────────────────────────

  /** True while frame advancement must be held. */
  get waitingForAudio(): boolean {
    return this._waitingForAudio;
  }

  /** Hold frame advancement until the current GOP's audio is scheduled, unless
   *  it already is. Safe to call when no audio will ever arrive: the timeout
   *  releases the gate regardless. */
  openGate(): void {
    if (this.currentGopAudioAvailable()) return;
    this._waitingForAudio = true;
    if (this._gateTimer !== null) clearTimeout(this._gateTimer);
    this._gateTimer = setTimeout(
      () => this.forceReleaseGate(),
      AudioTimeline.AUDIO_START_GATE_MS,
    );
  }

  /** Clear the gate and its timeout without resuming the loop. */
  releaseGate(): void {
    this._waitingForAudio = false;
    if (this._gateTimer !== null) {
      clearTimeout(this._gateTimer);
      this._gateTimer = null;
    }
  }

  /** Timeout fallback: release and resume regardless of audio. */
  private forceReleaseGate(): void {
    this.releaseGate();
    this.host.resumePlayLoop();
  }

  /** Called once the current GOP's audio lands: release the gate and resume. */
  private tryReleaseGate(): void {
    if (!this.host.playing || !this._waitingForAudio) return;
    if (!this.currentGopAudioAvailable()) return;
    this.releaseGate();
    this.host.resumePlayLoop();
  }

  /** Whether audio covering the current frame is decoded and schedulable — or
   *  the file has no audio track at all, in which case nothing is owed. */
  currentGopAudioAvailable(): boolean {
    const header = this.host.header;
    if (!header || header.audio_codec === 0) return true;
    const decoder = this.host.decoder;
    // Compressed legacy FLAC counts as available too: the players schedule it
    // through the per-frame `audio.play()` → `decodeAudioData` branch, so a
    // FLAC file must not sit behind the startup gate until the 4 s timeout.
    // A failed/silent Opus GOP clears `lastAudio` (empty bytes), so the length
    // check still holds the gate for exactly that case.
    if (
      decoder.lastAudio &&
      decoder.lastAudio.length > 0 &&
      decoder.lastAudioStartFrame <= this.host.currentFrame
    ) {
      return true;
    }
    // A decode-ahead result may have replaced `lastAudio` before the current
    // GOP's own audio; the pending map still holds it.
    for (const a of this._pending.values()) {
      if (a.startFrame <= this.host.currentFrame) return true;
    }
    return false;
  }

  // ── Pending PCM ───────────────────────────────────────────────────────

  /** Wire this to `Decoder.setAudioReadyCallback`. */
  readonly onAudioReady = (audio: PendingPcm & { generation: number }): void => {
    if (audio.generation !== this.host.decoder.audioGeneration) return;
    this._pending.set(audio.startFrame, audio);
    if (this.host.playing) {
      this.drain();
      this.tryReleaseGate();
    }
  };

  /** Place every pending GOP on the timeline, in start-frame order. */
  drain(): void {
    const header = this.host.header;
    if (!header) return;
    const pending = [...this._pending.values()].sort((a, b) => a.startFrame - b.startFrame);
    this._pending.clear();
    for (const audio of pending) {
      this.audio.scheduleGop(audio.bytes, audio.startFrame, header, {
        sampleRate: audio.sampleRate,
        channels: audio.channels,
        audioKey: `${audio.startFrame}:${audio.bytes.byteLength}:pcm`,
        playbackFrame: this.host.currentFrame,
      });
    }
  }

  /** Schedule the active GOP's PCM — for the first play after a paused load,
   *  where no audio-ready callback is pending. */
  scheduleCurrent(): void {
    const decoder = this.host.decoder;
    const header = this.host.header;
    const audio = decoder.lastAudio;
    if (!header || !decoder.lastAudioPcm || !audio || audio.length === 0) return;
    this.audio.scheduleGop(audio, decoder.lastAudioStartFrame, header, {
      sampleRate: decoder.lastAudioSampleRate,
      channels: decoder.lastAudioChannels,
      audioKey: `${decoder.lastAudioStartFrame}:${audio.byteLength}:pcm`,
      playbackFrame: this.host.currentFrame,
    });
  }

  /** Drop queued PCM. Callers pair this with `audio.resetTimeline()` on a seek,
   *  load or loop restart — the queued GOPs belong to the old epoch. */
  clearPending(): void {
    this._pending.clear();
  }

  /** Re-anchor the timeline and drop everything queued for the old epoch. */
  reset(): void {
    this.audio.resetTimeline();
    this._pending.clear();
  }

  // ── Hidden-tab keep-alive ─────────────────────────────────────────────
  //
  // Browsers suspend requestAnimationFrame in hidden tabs, so the play loop —
  // and with it the decode-ahead chain that feeds `scheduleGop` — stops
  // advancing. The Web Audio clock keeps running, so the scheduled GOPs play
  // out and then the queue runs dry: silence until the tab is shown again.
  // This timer advances the position to wherever the audio clock already is,
  // re-crossing GOP boundaries through the decoder so audio keeps flowing and
  // the picture is already in the right place when the user returns.

  startBackground(): void {
    if (this._bgTimer !== null || !this.host.header) return;
    this._bgTimer = setInterval(() => {
      const frame = this.backgroundTick();
      if (frame !== null) this.host.requestFrame(frame);
    }, AudioTimeline.BG_KEEPALIVE_MS);
  }

  stopBackground(): void {
    if (this._bgTimer !== null) {
      clearInterval(this._bgTimer);
      this._bgTimer = null;
    }
  }

  /**
   * Do the audio-side keep-alive work and report the frame the picture should
   * advance to, or null if it should stay put.
   *
   * Returning the target instead of rendering it is deliberate: the two views
   * serialise `showFrame` differently, and this class must not pick one.
   */
  backgroundTick(): number | null {
    const header = this.host.header;
    if (!this.host.playing || !header) {
      this.stopBackground();
      return null;
    }
    let target: number | null = null;
    const pos = this.audio.mediaPosition;
    const max = this.host.decoder.frameCount;
    if (pos !== null && max > 0) {
      const fps = header.framerate_num / header.framerate_den;
      const at = Math.min(max - 1, Math.max(0, Math.floor(pos * fps)));
      if (at > this.host.currentFrame) target = at;
      // EOF while hidden: nothing left to decode or schedule, so stop the
      // keep-alive. The view's play loop handles end-of-file when the tab
      // becomes visible again.
      if (this.host.currentFrame >= max - 1 && pos * fps >= max - 1) {
        this.stopBackground();
        return target;
      }
    }
    // Keep the fetch + decode-ahead chain warm even when the audio clock is
    // behind (a stalled first-GOP decode) or absent (no audio track).
    if (this.host.decoder.streaming) this.host.decoder.refreshPrefetch();
    this.drain();
    this.scheduleCurrent();
    return target;
  }

  // ── Lifecycle ─────────────────────────────────────────────────────────

  destroy(): void {
    this.stopBackground();
    this.releaseGate();
    this._pending.clear();
    this.audio.close();
  }
}
