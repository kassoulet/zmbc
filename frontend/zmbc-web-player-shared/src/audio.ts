/**
 * AudioPlayer — plays direct PCM from WASM and decodes legacy FLAC bytes via
 * the Web Audio API. Opus is decoded in Rust/WASM, so GOP transitions never
 * wait for the browser's per-GOP container decoder.
 *
 * Legacy files produce one compressed FLAC blob per GOP block. Opus GOPs
 * are decoded to interleaved f32 PCM in Rust/WASM before reaching this
 * class, so this class never invokes the browser decoder for Opus. We
 * cache the resulting AudioBuffer keyed by the payload identity so
 * re-plays of the same GOP are O(1).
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
 * duplicated byte-for-byte in zmbc-web-platform/src/player.ts and
 * zmbc-web-platform/src/watch.ts).
 */
import { audioTimelineSeconds, gopAudioOffset } from "./audio-sync";
import type { HeaderInfo } from "./decoder";

/** One `scheduleGop` decision, recorded for gap attribution.
 *
 *  Audio gaps have two independent causes and they need different fixes, so
 *  the trace is built to separate them:
 *   - **correctness** — the buffer does not fill its slot on the media
 *     timeline. Shows up as a non-zero `residual` between consecutive GOPs
 *     (`bufferDuration` vs the next GOP's `mediaStart` step).
 *   - **latency** — the buffer arrived after its slot had begun. Shows up as
 *     a non-zero `lateBy`, and as `epochAfter != epochBefore`.
 *  A mismatch between `ctxSampleRate` and `bufferSampleRate` means every
 *  buffer is being resampled, and `dropped` records GOPs that were refused. */
export interface AudioScheduleTrace {
  key: string;
  startFrame: number;
  /** Absolute media time this GOP's first sample belongs at (seconds). */
  mediaStart: number;
  /** Length of the decoded buffer (seconds), at `bufferSampleRate`. */
  bufferDuration: number;
  /** Web Audio clock time the buffer was aimed at. */
  scheduledAt: number;
  ctxNow: number;
  /** `ctxNow − scheduledAt` when positive: how far behind its slot it was. */
  lateBy: number;
  epochBefore: number | null;
  epochAfter: number | null;
  ctxSampleRate: number;
  bufferSampleRate: number;
  /** Why this GOP was refused, or null when it was scheduled. */
  dropped: "past" | null;
}

/** Rolled-up timeline health, for the player details overlay. */
export interface AudioTimelineDiagnostics {
  ctxSampleRate: number | null;
  bufferSampleRate: number | null;
  /** True when buffers are being resampled by the output path. */
  rateMismatch: boolean;
  /** Total seconds the epoch has been slid forward by late GOPs. */
  epochShiftTotal: number;
  lastLateBy: number;
  /** Largest |bufferDuration − media-timeline slot| over the trace window.
   *  Non-zero means the decoded GOP lengths and the timeline disagree. */
  worstBoundaryResidual: number;
  scheduled: number;
  duplicateDrops: number;
  pastDrops: number;
  anchorPastEndDrops: number;
}

declare global {
  interface Window {
    /** Debug hook installed by the players: prints the audio schedule trace
     *  and the rolled-up timeline diagnostics. Type `__zmbcAudioTrace()` in
     *  the console while a gap is audible. Documented in OPUS.md. */
    __zmbcAudioTrace?: () => void;
  }
}

/** Install the `__zmbcAudioTrace()` console hook for `player`. Returns a
 *  disposer the caller detaches in `destroy()` so a route change cannot leave
 *  the hook pointing at a closed AudioPlayer. */
export function installAudioTraceHook(player: AudioPlayer): () => void {
  const previous = window.__zmbcAudioTrace;
  window.__zmbcAudioTrace = () => {
    // eslint-disable-next-line no-console
    console.log(
      formatAudioTimelineTrace(player.timelineTrace),
      "\n\n",
      player.timelineDiagnostics,
    );
  };
  return () => {
    window.__zmbcAudioTrace = previous;
  };
}

/** Render a schedule trace as a fixed-width table for console inspection.
 *
 *  `resid` is `bufferDuration − (next mediaStart − this mediaStart)` in ms, the
 *  correctness signal; `late` is the latency signal. Both zero everywhere means
 *  the scheduler is doing its job and a remaining gap is elsewhere (output
 *  path, decoder, or the encoder). See OPUS.md for the decision tree. */
export function formatAudioTimelineTrace(
  trace: readonly AudioScheduleTrace[],
): string {
  if (trace.length === 0) return "(no GOPs scheduled yet)";
  const scheduled = trace.filter((t) => t.dropped === null);
  const slotOf = new Map<string, number>();
  const ordered = [...scheduled].sort((a, b) => a.startFrame - b.startFrame);
  for (let i = 0; i + 1 < ordered.length; i++) {
    slotOf.set(ordered[i].key, ordered[i + 1].mediaStart - ordered[i].mediaStart);
  }
  const ms = (v: number) => (v * 1000).toFixed(1);
  const head =
    "frame      media    bufDur   sched     now      late   resid  epochΔ  rate     state";
  const rows = trace.map((t) => {
    const slot = slotOf.get(t.key);
    const resid = slot !== undefined ? ms(t.bufferDuration - slot) : "—";
    const epochD =
      t.epochBefore !== null && t.epochAfter !== null
        ? ms(t.epochAfter - t.epochBefore)
        : "anchor";
    const rate =
      t.ctxSampleRate === t.bufferSampleRate
        ? String(t.ctxSampleRate)
        : `${t.bufferSampleRate}→${t.ctxSampleRate}`;
    return [
      String(t.startFrame).padStart(6),
      t.mediaStart.toFixed(3).padStart(9),
      t.bufferDuration.toFixed(3).padStart(9),
      t.scheduledAt.toFixed(3).padStart(8),
      t.ctxNow.toFixed(3).padStart(8),
      ms(t.lateBy).padStart(9),
      String(resid).padStart(7),
      String(epochD).padStart(7),
      rate.padStart(8),
      (t.dropped ?? "ok").padStart(6),
    ].join(" ");
  });
  return [head, ...rows].join("\n");
}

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
  /** Identity-based keys prevent two independent GOP buffers with the same
   *  byte offset/length from colliding in the decode cache. */
  private _audioIds = new WeakMap<Uint8Array, number>();
  private _nextAudioId = 1;
  /** Key of the audio data currently being played (for sequential-playback
   *  optimization — see `play()` docstring). */
  private _playingKey: string | null = null;
  /** `performance.now()` timestamp of the most recent `play()` call. Used
   *  to distinguish sequential playback from seeks within the same GOP. */
  private _lastPlayTime: number = 0;
  /** Web Audio start time corresponding to media time zero. Set when the
   * first GOP is scheduled and cleared on seek/reset. */
  private _audioEpochTime: number | null = null;
  /** Sources already placed on the Web Audio timeline, keyed by GOP. */
  private _scheduledSources = new Map<string, AudioBufferSourceNode>();
  /** Every GOP key placed on the CURRENT epoch, whether or not its source is
   *  still alive. `_scheduledSources` cannot serve as the dedup guard on its
   *  own: `onended` removes finished sources, and the players re-offer the
   *  current GOP on every play press and every hidden-tab keep-alive tick.
   *  Once a GOP's source had ended, the stale re-offer was scheduled again at
   *  `ctx.currentTime` (replaying it over live audio) and its "lateness" —
   *  a whole GOP — was added to the epoch, pushing every later GOP a full GOP
   *  duration into the future. Cleared only by `resetTimeline()`. */
  private _epochScheduledKeys = new Set<string>();

  // ── Gap diagnostics (see AudioScheduleTrace) ────────────────────────
  /** Ring of recent scheduling decisions, newest last. */
  private _trace: AudioScheduleTrace[] = [];
  private static readonly TRACE_CAPACITY = 256;
  private _epochShiftTotal = 0;
  private _lastLateBy = 0;
  private _duplicateDrops = 0;
  private _pastDrops = 0;
  private _anchorPastEndDrops = 0;

  private _recordTrace(entry: AudioScheduleTrace): void {
    this._trace.push(entry);
    if (this._trace.length > AudioPlayer.TRACE_CAPACITY) this._trace.shift();
  }

  /** Duration (seconds) of the crossfade ramp when transitioning between
   *  GOP blocks. The old source is faded out over this duration while the
   *  new source fades in — the overlap masks the decode-latency gap. */
  private static readonly CROSSFADE_MS = 0.08;

  /** Construct an AudioContext running at `rate` when the engine allows it.
   *
   *  Container PCM is always 48 kHz (the WASM decoder rejects anything else),
   *  but a default-constructed AudioContext adopts the *output device's* rate.
   *  Matching the two keeps every `AudioBuffer` on the sample-exact path
   *  instead of being resampled per source node, which is what
   *  `scheduleGop`'s butt-splice arithmetic assumes. Measured cost of the
   *  mismatch in Chromium is about −78 dB of broadband resampling error with
   *  no discontinuity at the splice, so this is correctness hygiene rather
   *  than a fix for audible gaps — see OPUS.md.
   *
   *  Engines that reject an explicit rate (older Safari/Firefox) fall back to
   *  the device rate, which still plays correctly. */
  private static createContext(rate?: number): AudioContext {
    if (rate !== undefined && Number.isFinite(rate) && rate > 0) {
      try {
        return new AudioContext({ sampleRate: rate });
      } catch {
        /* engine rejected the explicit rate — use the device default */
      }
    }
    return new AudioContext();
  }

  /** Get or create the AudioContext + master volume gain node.
   *
   *  @param preferredRate PCM sample rate of the content, when known. Only
   *   honoured on the call that actually creates the context.
   */
  private ensureCtx(preferredRate?: number): AudioContext {
    if (!this.ctx) {
      this.ctx = AudioPlayer.createContext(preferredRate);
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

  /** Decode and play raw FLAC bytes, or play interleaved f32 PCM from WASM,
   * at the given offset (seconds).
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
    audioBytes: Uint8Array,
    offsetSeconds: number = 0,
    opts?: {
      sequential?: boolean;
      pcm?: { sampleRate: number; channels: number };
      /** Stable GOP identity supplied by Decoder; avoids cache misses when
       *  a WASM getter returns a fresh Uint8Array wrapper. */
      audioKey?: string;
    },
  ): void {
    const ctx = this.ensureCtx(opts?.pcm?.sampleRate);
    if (ctx.state === "suspended") {
      ctx.resume(); // fire-and-forget; AudioContext resumes asynchronously
    }

    // Use the byte offset+length as a cheap cache key for this GOP buffer.
    const pcm = opts?.pcm;
    let audioId = this._audioIds.get(audioBytes);
    if (audioId === undefined) {
      audioId = this._nextAudioId++;
      this._audioIds.set(audioBytes, audioId);
    }
    const key = opts?.audioKey ?? (pcm
      ? `pcm:${audioId}:${audioBytes.byteLength}:${pcm.sampleRate}:${pcm.channels}`
      : `compressed:${audioId}:${audioBytes.byteLength}`);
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

    if (pcm) {
      if (
        pcm.channels < 1 || pcm.channels > 2 ||
        pcm.sampleRate <= 0 || !Number.isFinite(pcm.sampleRate) ||
        audioBytes.byteLength % 4 !== 0
      ) {
        return;
      }
      const samples = new Float32Array(
        audioBytes.buffer,
        audioBytes.byteOffset,
        audioBytes.byteLength / 4,
      );
      const frames = Math.floor(samples.length / pcm.channels);
      if (frames === 0) return;
      const ab = ctx.createBuffer(pcm.channels, frames, pcm.sampleRate);
      for (let channel = 0; channel < pcm.channels; channel++) {
        const channelData = ab.getChannelData(channel);
        for (let frame = 0; frame < frames; frame++) {
          channelData[frame] = samples[frame * pcm.channels + channel];
        }
      }
      this._cachedBuffer = ab;
      this._cachedKey = key;
      playBuffer(ab);
      return;
    }

    // the encoder strips the OpusTags Ogg page from every GOP's
    // Opus stream (~50–200 B saved per GOP). Browsers' Ogg demuxers
    // (FFmpeg-based) refuse to decode Opus without the OpusTags comment
    // page — decodeAudioData rejects the stripped stream and the player
    // is silent. Re-insert a minimal OpusTags page before decoding
    // (identity for FLAC/PCM and already-tagged streams).
    const decodeBytes = ensureOggOpusTags(audioBytes);
    const buf = decodeBytes.buffer.slice(
      decodeBytes.byteOffset,
      decodeBytes.byteOffset + decodeBytes.byteLength,
    ) as ArrayBuffer;
    ctx.decodeAudioData(buf)
      .then((ab) => {
        this._cachedBuffer = ab;
        this._cachedKey = key;
        playBuffer(ab);
      })
      .catch(() => { /* ignore decode errors */ });
  }

  /**
   * Schedule a direct-PCM GOP on the shared Web Audio timeline.
   *
   * Unlike `play()`, this never waits until the GOP becomes the active video
   * queue. The caller may provide the GOP as soon as decode-ahead finishes;
   * adjacent GOPs then use the exact rational media timestamp and can start
   * sample-contiguously. If a buffer arrives late (fetch/decode stall), it
   * starts immediately at the current playback position — no content is
   * skipped — and the timeline epoch is advanced by the stall so subsequent
   * GOPs remain sample-contiguous after it (the video is equally stalled at
   * the GOP boundary, so A/V alignment is preserved and the gap is a single
   * stall rather than one at every boundary). This path is intentionally
   * PCM-only: legacy compressed audio retains the asynchronous browser-
   * decoder fallback in `play()`.
   */
  scheduleGop(
    audioBytes: Uint8Array,
    startFrame: number,
    header: HeaderInfo,
    opts: {
      sampleRate: number;
      channels: number;
      audioKey?: string;
      /** Frame playback should resume from. Only consulted when anchoring
       *  the timeline (first schedule after load/seek) so a mid-GOP start
       *  plays from the current frame's offset inside the GOP instead of
       *  the GOP's first sample. Ignored for already-anchored GOPs. */
      playbackFrame?: number;
    },
  ): void {
    if (audioBytes.length === 0 || opts.channels < 1 || opts.channels > 2 ||
        opts.sampleRate <= 0 || !Number.isFinite(opts.sampleRate) ||
        audioBytes.byteLength % 4 !== 0) return;

    const ctx = this.ensureCtx(opts.sampleRate);
    if (ctx.state === "suspended") ctx.resume();

    const key = opts.audioKey ?? `timeline:${startFrame}:${audioBytes.byteLength}`;
    // Scheduled at most once per epoch — see `_epochScheduledKeys`.
    if (this._epochScheduledKeys.has(key)) {
      this._duplicateDrops++;
      return;
    }

    const samples = new Float32Array(
      audioBytes.buffer,
      audioBytes.byteOffset,
      audioBytes.byteLength / 4,
    );
    const frames = Math.floor(samples.length / opts.channels);
    if (frames === 0) return;
    // Duration is known without building the buffer, so a GOP that turns out
    // to be undue can be dropped before paying for the de-interleave below.
    const bufferDuration = frames / opts.sampleRate;

    const mediaStart = audioTimelineSeconds(startFrame, header);
    const epochBefore = this._audioEpochTime;

    // Anchor the timeline on the first schedule after load/seek, always on
    // the *playback* frame when the caller supplied one. Two directions:
    //  - playback is inside this GOP (seek mid-GOP): also start the buffer at
    //    the corresponding in-GOP offset so the anchor doesn't replay audio
    //    the video has passed. A seek near a GOP's end can push that offset
    //    past this buffer — return without touching the epoch so the next
    //    (containing) GOP anchors instead.
    //  - this GOP starts AFTER the playback frame (its own GOP's audio never
    //    arrived, or the startup gate timed out): it must land where the video
    //    will reach it, not immediately. Anchoring on the GOP's own media time
    //    started it at once, silencing everything up to it and leaving audio
    //    permanently ahead of the picture.
    let offset = 0;
    if (this._audioEpochTime === null) {
      const anchorFrame = opts.playbackFrame ?? startFrame;
      if (anchorFrame > startFrame) {
        offset = gopAudioOffset(anchorFrame, startFrame, header);
        if (offset >= bufferDuration) {
          this._anchorPastEndDrops++;
          return;
        }
      }
      this._audioEpochTime = ctx.currentTime - audioTimelineSeconds(anchorFrame, header);
    }
    const scheduledAt = this._audioEpochTime + mediaStart;

    // Wholly in the past: every sample of this GOP was already due. Playing it
    // now would lay stale audio over whatever is live, and treating its age as
    // "lateness" below would drag the epoch forward by up to a full GOP.
    // Dropping it is the only correct option — the content is gone either way.
    if (scheduledAt + bufferDuration <= ctx.currentTime) {
      this._pastDrops++;
      this._recordTrace({
        key,
        startFrame,
        mediaStart,
        bufferDuration,
        scheduledAt,
        ctxNow: ctx.currentTime,
        lateBy: ctx.currentTime - scheduledAt,
        epochBefore,
        epochAfter: this._audioEpochTime,
        ctxSampleRate: ctx.sampleRate,
        bufferSampleRate: opts.sampleRate,
        dropped: "past",
      });
      return;
    }

    const buffer = ctx.createBuffer(opts.channels, frames, opts.sampleRate);
    for (let channel = 0; channel < opts.channels; channel++) {
      const channelData = buffer.getChannelData(channel);
      for (let frame = 0; frame < frames; frame++) {
        channelData[frame] = samples[frame * opts.channels + channel];
      }
    }

    const lateBy = Math.max(0, ctx.currentTime - scheduledAt);
    // A late callback must not try to start in the past, and must not skip
    // content or leave a silent hole: start now at the playback offset and
    // shift the epoch forward by the stall so the timeline stays continuous.
    // The epoch shift keeps *audio* contiguous but moves the audio clock
    // relative to the video clock, so the players follow `mediaPosition`
    // rather than the wall clock — otherwise each stall becomes permanent
    // A/V drift. When the anchor started mid-GOP (offset > 0) the buffer
    // deliberately begins at `now` and the next GOP must land where the
    // current buffer ends — shifting the epoch here would double-advance the
    // timeline and leave a gap of `offset` seconds before the next GOP.
    const when = Math.max(ctx.currentTime, scheduledAt);
    if (lateBy > 0 && offset === 0) {
      this._audioEpochTime += lateBy;
      this._epochShiftTotal += lateBy;
    }
    this._lastLateBy = lateBy;
    this._recordTrace({
      key,
      startFrame,
      mediaStart,
      bufferDuration,
      scheduledAt,
      ctxNow: ctx.currentTime,
      lateBy,
      epochBefore,
      epochAfter: this._audioEpochTime,
      ctxSampleRate: ctx.sampleRate,
      bufferSampleRate: opts.sampleRate,
      dropped: null,
    });

    const src = ctx.createBufferSource();
    src.buffer = buffer;
    const gain = ctx.createGain();
    gain.gain.value = 1;
    src.connect(gain);
    const volGain = this.ensureVolumeGain();
    if (volGain) gain.connect(volGain);
    else gain.connect(ctx.destination);
    this._scheduledSources.set(key, src);
    this._epochScheduledKeys.add(key);
    src.onended = () => {
      if (this._scheduledSources.get(key) === src) this._scheduledSources.delete(key);
      if (this._src === src) {
        this._src = null;
        this._gain = null;
      }
    };
    this._src = src;
    this._gain = gain;
    src.start(when, offset);
  }

  /** Discard timeline sources after a seek. Pause/resume deliberately does
   * not call this: suspending the context preserves the current position. */
  resetTimeline(): void {
    const now = this.ctx?.currentTime ?? 0;
    const scheduled = new Set(this._scheduledSources.values());
    for (const src of this._scheduledSources.values()) {
      try { src.stop(now); } catch { /* already ended */ }
    }
    // `play()` sources are not in `_scheduledSources`; stop the active one
    // too so a seek or track change cannot resume stale compressed audio.
    if (this._src && !scheduled.has(this._src)) {
      try { this._src.stop(now); } catch { /* already ended */ }
    }
    this._scheduledSources.clear();
    // The dedup set is per-epoch: a seek re-anchors, so the same GOP legitimately
    // needs scheduling again against the new epoch.
    this._epochScheduledKeys.clear();
    this._audioEpochTime = null;
    this._src = null;
    this._gain = null;
    this._playingKey = null;
  }

  // ── Gap diagnostics ─────────────────────────────────────────────────

  /** Recent scheduling decisions, oldest first. Dump this when investigating
   *  audio gaps — the field docs on [`AudioScheduleTrace`] say which cause
   *  each field discriminates. */
  get timelineTrace(): readonly AudioScheduleTrace[] {
    return this._trace;
  }

  /** Rolled-up timeline health for the details overlay.
   *
   *  `worstBoundaryResidual` pairs consecutive *scheduled* GOPs by start frame
   *  and compares each buffer's length against the step to the next GOP's
   *  media start. Zero means decoded GOP lengths tile the timeline exactly, so
   *  any remaining gap is a latency or scheduling problem, not a sample-count
   *  problem. */
  get timelineDiagnostics(): AudioTimelineDiagnostics {
    const scheduled = this._trace.filter((t) => t.dropped === null);
    const ordered = [...scheduled].sort((a, b) => a.startFrame - b.startFrame);
    let worst = 0;
    for (let i = 0; i + 1 < ordered.length; i++) {
      const slot = ordered[i + 1].mediaStart - ordered[i].mediaStart;
      // Adjacent GOPs only: a gap in the sequence (seek, drop) is not a residual.
      if (slot <= 0) continue;
      const residual = Math.abs(ordered[i].bufferDuration - slot);
      if (residual > worst && residual < slot) worst = residual;
    }
    const last = this._trace[this._trace.length - 1];
    return {
      ctxSampleRate: this.ctx?.sampleRate ?? null,
      bufferSampleRate: last?.bufferSampleRate ?? null,
      rateMismatch: last !== undefined && last.ctxSampleRate !== last.bufferSampleRate,
      epochShiftTotal: this._epochShiftTotal,
      lastLateBy: this._lastLateBy,
      worstBoundaryResidual: worst,
      scheduled: scheduled.length,
      duplicateDrops: this._duplicateDrops,
      pastDrops: this._pastDrops,
      anchorPastEndDrops: this._anchorPastEndDrops,
    };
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

  /** Media time (seconds) on the Web Audio clock relative to the timeline
   *  anchor, or null when the timeline has never been anchored (no audio
   *  scheduled yet — e.g. a no-audio file). Players use this to keep the
   *  video position in sync with the audio clock while the tab is hidden:
   *  rAF (which normally advances the video) is suspended for hidden tabs,
   *  but the Web Audio clock keeps running, so the player advances the
   *  video to wherever the audio already is. */
  get mediaPosition(): number | null {
    if (!this.ctx || this._audioEpochTime === null) return null;
    return this.ctx.currentTime - this._audioEpochTime;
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
    this._scheduledSources.clear();
    this._epochScheduledKeys.clear();
    this._audioEpochTime = null;
    this._audioIds = new WeakMap();
    this._nextAudioId = 1;
    this._trace = [];
    this._epochShiftTotal = 0;
    this._lastLateBy = 0;
    this._duplicateDrops = 0;
    this._pastDrops = 0;
    this._anchorPastEndDrops = 0;
    this.ctx?.close();
    this.ctx = null;
  }
}

// ── Ogg Opus OpusTags repair (the encoder strips this page, ) ────
//
// The container stores one Ogg Opus stream per GOP, produced by
// `encode_pcm_to_opus` → `strip_opus_tags`. The strip drops the redundant
// OpusTags comment page to save ~50–200 B/GOP. Native decoders (Rust
// verify/e2e) tolerate the omission, but browsers' demuxers do not:
// FFmpeg's Ogg Opus demuxer errors with "Broken file, missing OpusTags"
// when an audio packet arrives before the OpusTags page, so
// `decodeAudioData` rejects the stream and the web player is silent.
// `ensureOggOpusTags` rebuilds a minimal valid OpusTags page (empty
// vendor string + zero comments) and splices it between the OpusHead
// page and the first audio page, restoring what the browser expects
// without giving back the saved bytes in the container.

/**
 * Ogg CRC-32 — polynomial `0x04C11DB7`, init 0, non-reflected, no final
 * XOR. This is the checksum Ogg pages carry in header bytes 22..26
 * (computed with the CRC field zeroed). Exported for unit tests (the
 * golden values were produced by an independent reference implementation
 * and match the CRCs ffmpeg writes).
 */
export function oggCrc32(data: Uint8Array): number {
  let crc = 0;
  for (let i = 0; i < data.length; i++) {
    crc ^= data[i] << 24;
    for (let j = 0; j < 8; j++) {
      // `crc & 0x80000000` is truthy for negative (high-bit-set) int32.
      crc = crc & 0x80000000 ? ((crc << 1) ^ 0x04c11db7) : (crc << 1);
      crc >>>= 0; // keep the running value an unsigned 32-bit int
    }
  }
  return crc >>> 0;
}

interface OggPageInfo {
  /** Byte offset one past the page end (start of the next page). */
  end: number;
  /** Ogg bitstream serial number. */
  serial: number;
  /** Page sequence number. */
  seqno: number;
  /** Page payload (concatenated lacing segments). */
  payload: Uint8Array;
}

/** Parse the leading Ogg pages of `bytes`; stops at the first byte that
 *  isn't a page start. Returns an empty array when `bytes` isn't Ogg. */
function parseOggPages(bytes: Uint8Array): OggPageInfo[] {
  const pages: OggPageInfo[] = [];
  let pos = 0;
  while (
    pos + 27 <= bytes.length &&
    bytes[pos] === 0x4f &&
    bytes[pos + 1] === 0x67 &&
    bytes[pos + 2] === 0x67 &&
    bytes[pos + 3] === 0x53 // "OggS"
  ) {
    const nseg = bytes[pos + 26];
    const segTableStart = pos + 27;
    if (segTableStart + nseg > bytes.length) break;
    let payloadLen = 0;
    for (let i = 0; i < nseg; i++) payloadLen += bytes[segTableStart + i];
    const payloadStart = segTableStart + nseg;
    const end = payloadStart + payloadLen;
    if (end > bytes.length) break;
    pages.push({
      end,
      serial:
        (bytes[pos + 14] |
          (bytes[pos + 15] << 8) |
          (bytes[pos + 16] << 16) |
          (bytes[pos + 17] << 24)) >>>
        0,
      seqno:
        (bytes[pos + 18] |
          (bytes[pos + 19] << 8) |
          (bytes[pos + 20] << 16) |
          (bytes[pos + 21] << 24)) >>>
        0,
      payload: bytes.subarray(payloadStart, end),
    });
    pos = end;
  }
  return pages;
}

function startsWith(bytes: Uint8Array, off: number, magic: number[]): boolean {
  if (off + magic.length > bytes.length) return false;
  for (let i = 0; i < magic.length; i++) {
    if (bytes[off + i] !== magic[i]) return false;
  }
  return true;
}

/** Build a single Ogg page carrying `payload` (with a valid CRC). */
function buildOggPage(serial: number, seqno: number, payload: Uint8Array): Uint8Array {
  // Lacing table: split the payload into ≤ 255-byte segments.
  const lacing: number[] = [];
  if (payload.length === 0) {
    lacing.push(0);
  } else {
    for (let rem = payload.length; rem > 0; ) {
      const chunk = Math.min(255, rem);
      lacing.push(chunk);
      rem -= chunk;
    }
  }
  const page = new Uint8Array(27 + lacing.length + payload.length);
  page[0] = 0x4f;
  page[1] = 0x67;
  page[2] = 0x67;
  page[3] = 0x53; // "OggS"
  // bytes 4 (version 0), 5 (header type 0 — not BOS/EOS) and the 8-byte
  // granule position (6..13) stay zero: a header page carries no audio.
  page[14] = serial & 0xff;
  page[15] = (serial >>> 8) & 0xff;
  page[16] = (serial >>> 16) & 0xff;
  page[17] = (serial >>> 24) & 0xff;
  page[18] = seqno & 0xff;
  page[19] = (seqno >>> 8) & 0xff;
  page[20] = (seqno >>> 16) & 0xff;
  page[21] = (seqno >>> 24) & 0xff;
  // CRC (22..25) is zero while computing, patched below.
  page[26] = lacing.length;
  for (let i = 0; i < lacing.length; i++) page[27 + i] = lacing[i];
  page.set(payload, 27 + lacing.length);
  const crc = oggCrc32(page);
  page[22] = crc & 0xff;
  page[23] = (crc >>> 8) & 0xff;
  page[24] = (crc >>> 16) & 0xff;
  page[25] = (crc >>> 24) & 0xff;
  return page;
}

/**
 * Re-insert the OpusTags Ogg page into a per-GOP Ogg Opus stream that
 * lacks it (the encoder strips it — ). Browsers refuse to decode
 * Opus without the comment header, so without this the web player has no
 * sound. Returns a NEW buffer when a repair was needed; returns the input
 * unchanged (same reference) for FLAC/PCM, non-Ogg data, and Opus streams
 * that already carry OpusTags.
 */
export function ensureOggOpusTags(bytes: Uint8Array): Uint8Array {
  const pages = parseOggPages(bytes);
  if (pages.length < 2) return bytes;
  const head = pages[0];
  const headMagic = [0x4f, 0x70, 0x75, 0x73, 0x48, 0x65, 0x61, 0x64]; // "OpusHead"
  if (!startsWith(head.payload, 0, headMagic)) return bytes; // not Opus
  const tagsMagic = [0x4f, 0x70, 0x75, 0x73, 0x54, 0x61, 0x67, 0x73]; // "OpusTags"
  if (startsWith(pages[1].payload, 0, tagsMagic)) return bytes; // already present

  // Minimal OpusTags payload: magic + vendor-string length (0) + comment
  // count (0). The trailer bytes are already zero.
  const tags = new Uint8Array(16);
  tags.set([0x4f, 0x70, 0x75, 0x73, 0x54, 0x61, 0x67, 0x73]);

  // The stripped stream's audio pages keep their original sequence
  // numbers (OpusHead=0, then 2, 3, … after the removed page 1), so a
  // freshly-numbered seqno = head.seqno + 1 makes the sequence contiguous
  // again. Granule position 0 matches a header page (RFC 7845 §3).
  const tagsPage = buildOggPage(head.serial, head.seqno + 1, tags);
  const out = new Uint8Array(bytes.length + tagsPage.length);
  out.set(bytes.subarray(0, head.end), 0);
  out.set(tagsPage, head.end);
  out.set(bytes.subarray(head.end), head.end + tagsPage.length);
  return out;
}
