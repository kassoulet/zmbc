/**
 * @vitest-environment jsdom
 *
 * Unit tests for AudioPlayer — sequential-playback optimization, cache
 * behaviour, and cleanup.
 *
 * The Web Audio API (AudioContext, AudioBufferSourceNode, AudioBuffer)
 * is mocked via vi.stubGlobal so tests can verify call counts without
 * needing a real browser audio stack.
 */
import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { AudioPlayer } from "zmbc-web-player-shared/audio";
import type { HeaderInfo } from "zmbc-web-player-shared/decoder";

// ── Mock Web Audio API types ───────────────────────────────────────────

/** Mock AudioParam (the `.gain` property of a GainNode). */
class MockAudioParam {
  private _value = 1;
  get value(): number {
    return this._value;
  }
  set value(v: number) {
    this._value = v;
  }
  setValueAtTime = vi.fn((v: number, _t: number) => {
    this._value = v;
    return this as unknown as AudioParam;
  });
  linearRampToValueAtTime = vi.fn((v: number, _t: number) => {
    this._value = v;
    return this as unknown as AudioParam;
  });
}

class MockGainNode {
  gain = new MockAudioParam() as unknown as AudioParam;
  connect = vi.fn().mockReturnThis();
  disconnect = vi.fn();
}

class MockAudioBufferSourceNode {
  buffer: AudioBuffer | null = null;
  connect = vi.fn().mockReturnThis();
  start = vi.fn();
  stop = vi.fn();
}

class MockAudioBuffer {
  duration = 1;
  numberOfChannels = 2;
  sampleRate = 44100;
  length = 0;
  /** Per-channel storage, so tests can assert what actually landed where. */
  channels: Float32Array[] = [];
  getChannelData(channel = 0) {
    return this.channels[channel] ?? new Float32Array(0);
  }
  /** Real `copyToChannel` semantics: the source must be one contiguous run of
   *  that channel's samples. The player relies on this to avoid de-interleaving
   *  on the main thread, so the mock enforces the length contract. */
  copyToChannel(source: Float32Array, channel: number, startInChannel = 0) {
    if (!this.channels[channel]) {
      this.channels[channel] = new Float32Array(this.length);
    }
    if (startInChannel + source.length > this.length) {
      throw new Error(
        `copyToChannel overflow: ${source.length} samples at ${startInChannel} into ${this.length}`,
      );
    }
    this.channels[channel].set(source, startInChannel);
  }
}

/** All sources created by the mock AudioContext, indexed in creation order. */
let createdSources: MockAudioBufferSourceNode[] = [];
/** All gain nodes created by the mock AudioContext. */
let createdGains: MockGainNode[] = [];
/** Every AudioBuffer created, so tests can inspect the samples written. */
let createdBuffers: MockAudioBuffer[] = [];
/** Output-device rate the mock falls back to when no rate is requested. */
let deviceRate = 44_100;
/** Options each `new AudioContext(...)` was constructed with. */
let ctxOptions: (AudioContextOptions | undefined)[] = [];
/** When true, `new AudioContext({sampleRate})` throws — models the older
 *  Safari/Firefox behaviour the fallback in `createContext` exists for. */
let rejectExplicitRate = false;

class MockAudioContext {
  state: AudioContextState = "running";
  currentTime = 0;
  destination = {};
  /** Rate the context actually runs at. Real engines clamp/ignore the
   *  requested rate; `deviceRate` below models an engine that does. */
  sampleRate: number;
  constructor(options?: AudioContextOptions) {
    this.sampleRate = options?.sampleRate ?? deviceRate;
  }
  createBufferSource = vi.fn(() => {
    const src = new MockAudioBufferSourceNode();
    createdSources.push(src);
    return src as unknown as AudioBufferSourceNode;
  });
  createGain = vi.fn(() => {
    const g = new MockGainNode();
    createdGains.push(g);
    return g as unknown as GainNode;
  });
  createBuffer = vi.fn(
    (numberOfChannels: number, length: number, sampleRate: number): AudioBuffer => {
      const buffer = new MockAudioBuffer();
      buffer.numberOfChannels = numberOfChannels;
      buffer.sampleRate = sampleRate;
      buffer.length = length;
      buffer.duration = length / sampleRate;
      buffer.channels = Array.from(
        { length: numberOfChannels },
        () => new Float32Array(length),
      );
      createdBuffers.push(buffer);
      return buffer as unknown as AudioBuffer;
    },
  );
  decodeAudioData = vi.fn(
    (_buf: ArrayBuffer): Promise<AudioBuffer> =>
      Promise.resolve(new MockAudioBuffer() as unknown as AudioBuffer),
  );
  resume = vi.fn(() => { this.state = "running"; });
  suspend = vi.fn(() => { this.state = "suspended"; });
  close = vi.fn();
}

let audioCtx: MockAudioContext;

beforeEach(() => {
  vi.useFakeTimers();
  createdSources = [];
  createdGains = [];
  createdBuffers = [];
  ctxOptions = [];
  deviceRate = 44_100;
  rejectExplicitRate = false;
  audioCtx = new MockAudioContext({ sampleRate: 48_000 });
  // Use a regular function (not arrow) so `new AudioContext()` works —
  // arrow functions are not constructors in JavaScript.
  vi.stubGlobal(
    "AudioContext",
    vi.fn(function (options?: AudioContextOptions) {
      ctxOptions.push(options);
      if (rejectExplicitRate && options?.sampleRate !== undefined) {
        throw new Error("sampleRate not supported");
      }
      audioCtx.sampleRate = options?.sampleRate ?? deviceRate;
      return audioCtx as unknown as AudioContext;
    }),
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

/** Flush the microtask queue. Use this after calling `play()` to let the
 *  async `decodeAudioData().then(...)` callback fire. */
expect.extend({
  toBeCloseToArray(received: ArrayLike<number>, expected: number[]) {
    const got = Array.from(received);
    const pass =
      got.length === expected.length &&
      got.every((v, i) => Math.abs(v - expected[i]) < 1e-6);
    return {
      pass,
      message: () => `expected [${got}] to be close to [${expected}]`,
    };
  },
});

declare module "vitest" {
  interface Assertion<T = any> {
    toBeCloseToArray(expected: number[]): T;
  }
}

async function flushMicrotasks(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
}

// ═══════════════════════════════════════════════════════════════════════
// Constructor / close
// ═══════════════════════════════════════════════════════════════════════

describe("AudioPlayer constructor / close", () => {
  it("close() cleans up all internal state without throwing", () => {
    const p = new AudioPlayer();
    expect(() => p.close()).not.toThrow();
    // Can be called multiple times (idempotent).
    expect(() => p.close()).not.toThrow();
  });

  it("close() after play() calls AudioContext.close()", () => {
    const p = new AudioPlayer();
    const bytes = new Uint8Array([0x66, 0x4C, 0x61, 0x43]); // "fLaC"
    // Call play to create AudioContext
    p.play(bytes);
    p.close();
    expect(audioCtx.close).toHaveBeenCalledTimes(1);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// First play()
// ═══════════════════════════════════════════════════════════════════════

describe("first play() call", () => {
  it("creates AudioContext lazily on first play", () => {
    const p = new AudioPlayer();
    expect((p as any).ctx).toBeNull();
    const bytes = new Uint8Array(10);
    p.play(bytes);
    // AudioContext should be created by ensureCtx()
    expect((audioCtx as any).state).toBe("running");
  });

  it("calls decodeAudioData with the provided bytes", () => {
    const p = new AudioPlayer();
    const bytes = new Uint8Array(10);
    p.play(bytes);
    expect(audioCtx.decodeAudioData).toHaveBeenCalledTimes(1);
  });

  it("sets the playing key early to prevent redundant async decodes", async () => {
    const p = new AudioPlayer();
    const bytes = new Uint8Array(10);

    // First play: synchronous, starts async decodeAudioData.
    // _playingKey is set BEFORE decodeAudioData is called.
    p.play(bytes);
    expect(audioCtx.decodeAudioData).toHaveBeenCalledTimes(1);

    // Let the first async decode complete (creates the source).
    await flushMicrotasks();

    // Second play with same bytes within 50ms:
    // Should return early WITHOUT calling decodeAudioData again.
    p.play(bytes);
    expect(audioCtx.decodeAudioData).toHaveBeenCalledTimes(1);
    expect(audioCtx.createBufferSource).toHaveBeenCalledTimes(1);
  });

  it("creates an AudioBufferSourceNode after async decode completes", async () => {
    const p = new AudioPlayer();
    const bytes = new Uint8Array(10);
    p.play(bytes);
    expect(audioCtx.createBufferSource).not.toHaveBeenCalled();

    await flushMicrotasks();

    // After the microtask queue is drained, playBuffer() should have been called.
    expect(audioCtx.createBufferSource).toHaveBeenCalledTimes(1);
    expect(createdSources[0].start).toHaveBeenCalledWith(0, 0);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Sequential-playback optimization
// ═══════════════════════════════════════════════════════════════════════

describe("sequential-playback optimization", () => {
  it("skips source restart when same bytes called within 50ms", async () => {
    const p = new AudioPlayer();
    const bytes = new Uint8Array(10);

    // First play: start async decode.
    p.play(bytes);
    await flushMicrotasks();
    // Now the source should be playing (created by playBuffer).
    expect(audioCtx.createBufferSource).toHaveBeenCalledTimes(1);

    // Second play with same bytes at the same fake time (gap = 0ms < 50ms).
    p.play(bytes);

    // Should NOT have created a new source (early-return).
    expect(audioCtx.createBufferSource).toHaveBeenCalledTimes(1);
    // Should NOT have called decodeAudioData again (cache hit + early-return).
    expect(audioCtx.decodeAudioData).toHaveBeenCalledTimes(1);
    // The original source should NOT have been stopped.
    expect(createdSources[0].stop).not.toHaveBeenCalled();
  });

  it("does not restart source when gap is < 50ms (e.g. 16ms = 60fps)", async () => {
    const p = new AudioPlayer();
    const bytes = new Uint8Array(10);

    p.play(bytes);
    await flushMicrotasks();
    expect(audioCtx.createBufferSource).toHaveBeenCalledTimes(1);

    // Advance fake clock by 16ms (≈ 60fps frame interval).
    vi.advanceTimersByTime(16);

    p.play(bytes);

    // Should still early-return (16ms < 50ms).
    expect(audioCtx.createBufferSource).toHaveBeenCalledTimes(1);
    expect(audioCtx.decodeAudioData).toHaveBeenCalledTimes(1);
    expect(createdSources[0].stop).not.toHaveBeenCalled();
  });

  it("restarts source when same bytes called after >= 50ms gap (seek within GOP)", async () => {
    const p = new AudioPlayer();
    const bytes = new Uint8Array(10);

    p.play(bytes);
    await flushMicrotasks();
    expect(audioCtx.createBufferSource).toHaveBeenCalledTimes(1);

    // Advance fake clock by 100ms (well beyond 50ms threshold).
    vi.advanceTimersByTime(100);

    p.play(bytes);

    // Should have created a NEW source (seek restart).
    expect(audioCtx.createBufferSource).toHaveBeenCalledTimes(2);
    // Should NOT have called decodeAudioData again (cache hit).
    expect(audioCtx.decodeAudioData).toHaveBeenCalledTimes(1);
    // The OLD source should have been stopped.
    expect(createdSources[0].stop).toHaveBeenCalledTimes(1);
    // The NEW source should start from the new offset.
    expect(createdSources[1].start).toHaveBeenCalledWith(0, 0);
  });

  it("uses seek offset when restarting after >= 50ms gap", async () => {
    const p = new AudioPlayer();
    const bytes = new Uint8Array(10);

    p.play(bytes, 0);
    await flushMicrotasks();
    expect(createdSources[0].start).toHaveBeenCalledWith(0, 0);

    // Advance 100ms (seek gap).
    vi.advanceTimersByTime(100);

    const seekOffset = 2.5; // seconds into the GOP
    p.play(bytes, seekOffset);

    expect(audioCtx.createBufferSource).toHaveBeenCalledTimes(2);
    expect(createdSources[1].start).toHaveBeenCalledWith(0, seekOffset);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// GOP change (different audio bytes)
// ═══════════════════════════════════════════════════════════════════════

describe("GOP change (different audio bytes)", () => {
  it("restarts source with new bytes even within 50ms window", async () => {
    const p = new AudioPlayer();
    const gop1Bytes = new Uint8Array(10);
    const gop2Bytes = new Uint8Array(20);

    p.play(gop1Bytes);
    await flushMicrotasks();
    expect(audioCtx.createBufferSource).toHaveBeenCalledTimes(1);

    // Same fake time (gap = 0ms < 50ms), but different bytes = new GOP.
    p.play(gop2Bytes);
    // Await the async decode so the new source is created.
    await flushMicrotasks();

    // Should have created a new source (GOP changed).
    expect(audioCtx.createBufferSource).toHaveBeenCalledTimes(2);
    // Should have called decodeAudioData for the new GOP.
    expect(audioCtx.decodeAudioData).toHaveBeenCalledTimes(2);
    // Old source should be stopped.
    expect(createdSources[0].stop).toHaveBeenCalledTimes(1);
  });

  it("re-uses cached buffer when GOP bytes match a previously decoded GOP", async () => {
    const p = new AudioPlayer();
    const gop1Bytes = new Uint8Array(10);

    // Play GOP 1 → async decode → cache.
    p.play(gop1Bytes);
    await flushMicrotasks();
    expect(audioCtx.decodeAudioData).toHaveBeenCalledTimes(1);

    // Advance clock beyond 50ms so we don't early-return.
    vi.advanceTimersByTime(100);

    // Play GOP 1 again → should hit cache, NOT call decodeAudioData.
    p.play(gop1Bytes);
    await flushMicrotasks();

    expect(audioCtx.decodeAudioData).toHaveBeenCalledTimes(1); // no new decode
    expect(audioCtx.createBufferSource).toHaveBeenCalledTimes(2); // new source
    expect(createdSources[1].start).toHaveBeenCalledWith(0, 0);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// AudioContext suspended
// ═══════════════════════════════════════════════════════════════════════

const timelineHeader: HeaderInfo = {
  width: 320,
  height: 200,
  framerate_num: 30,
  framerate_den: 1,
  pixel_format: 0x20,
  compression: 1,
  audio_codec: 3,
  audio_channels: 2,
  audio_sample_rate: 48_000,
  audio_bits_per_sample: 0,
  flags: 0,
  frame_count: 120,
  display_aspect_ratio: 0,
};

describe("timeline PCM scheduling", () => {
  it("schedules adjacent GOPs at one absolute media timeline", () => {
    const p = new AudioPlayer();
    const gop0 = new Float32Array(2 * 48); // 1 ms, stereo
    const gop1 = new Float32Array(2 * 48);

    p.scheduleGop(new Uint8Array(gop0.buffer), 0, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-0",
    });
    p.scheduleGop(new Uint8Array(gop1.buffer), 30, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-1",
    });

    expect(createdSources).toHaveLength(2);
    expect(createdSources[0].start).toHaveBeenCalledWith(0, 0);
    // 30 video frames at 30fps = exactly one second on the media timeline.
    expect(createdSources[1].start).toHaveBeenCalledWith(1, 0);
  });

  it("starts a late GOP immediately without skipping content", () => {
    const p = new AudioPlayer();
    const gop = new Float32Array(2 * 96_000); // 2 seconds, stereo
    p.scheduleGop(new Uint8Array(gop.buffer), 0, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-0",
    });
    // The GOP's media start is 1s; make the callback arrive 250ms late.
    audioCtx.currentTime = 1.25;
    p.scheduleGop(new Uint8Array(gop.buffer), 30, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-1",
    });

    // Starts at `now` (not in the past) with NO offset — the stalled content
    // is not skipped; the epoch shift (below) keeps subsequent GOPs
    // contiguous instead of cascading one gap per boundary.
    expect(createdSources[1].start).toHaveBeenCalledWith(1.25, 0);
  });

  it("shifts the timeline epoch by the stall so the next GOP stays contiguous", () => {
    const p = new AudioPlayer();
    const gop = new Float32Array(2 * 96_000); // 2 seconds, stereo
    const bytes = new Uint8Array(gop.buffer);
    p.scheduleGop(bytes, 0, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-0",
    });
    // GOP at media 1s arrives 250ms late → epoch advances by 0.25s.
    audioCtx.currentTime = 1.25;
    p.scheduleGop(bytes, 30, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-1",
    });
    // GOP at media 2s: without the epoch shift it would be scheduled at
    // 2.0 (in the past relative to gop-1's 1.25 start) → another gap.
    p.scheduleGop(bytes, 60, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-2",
    });

    // 2.25 = gop-1's 1.25 start + one GOP media span, not the raw 2.0.
    expect(createdSources[2].start).toHaveBeenCalledWith(2.25, 0);
  });

  it("mediaPosition is null before the timeline is anchored", () => {
    const p = new AudioPlayer();
    expect(p.mediaPosition).toBeNull();
    // Even after a context exists (play() creates it), no epoch means no
    // position — files without audio never anchor the timeline.
    const bytes = new Uint8Array([0x66, 0x4C, 0x61, 0x43]); // "fLaC"
    p.play(bytes);
    expect(p.mediaPosition).toBeNull();
  });

  it("mediaPosition tracks the audio clock once the timeline is anchored", () => {
    const p = new AudioPlayer();
    const gop = new Float32Array(2 * 48_000); // 1s stereo
    p.scheduleGop(new Uint8Array(gop.buffer), 0, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-0",
    });
    // Anchored at ctx.currentTime (0) for media time 0.
    expect(p.mediaPosition).toBe(0);
    audioCtx.currentTime = 5;
    expect(p.mediaPosition).toBe(5);
  });

  it("mediaPosition survives epoch shifts from late GOPs (stall-adjusted)", () => {
    const p = new AudioPlayer();
    const gop = new Float32Array(2 * 96_000); // 2s stereo
    const bytes = new Uint8Array(gop.buffer);
    p.scheduleGop(bytes, 0, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-0",
    });
    audioCtx.currentTime = 1.25; // GOP at media 1s arrives 250ms late
    p.scheduleGop(bytes, 30, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-1",
    });
    // Epoch was shifted forward by the stall (0.25s), so media position
    // tracks the *content* timeline, not the raw ctx clock: when GOP-1's
    // content (media 1.0) starts at ctx 1.25, the video must be at frame
    // 30 — mediaPosition 1.0, not 1.25. This is exactly what the hidden-tab
    // keep-alive uses to park the video on the frame the audio is playing.
    expect(p.mediaPosition).toBe(1.0);
    audioCtx.currentTime = 2.5;
    expect(p.mediaPosition).toBe(2.25);
  });

  it("anchors a mid-GOP start at the playback frame without double-advancing", () => {
    const p = new AudioPlayer();
    // One GOP covers 30 frames = 1s of stereo audio at 48kHz.
    const gop = new Float32Array(2 * 48_000);
    const bytes = new Uint8Array(gop.buffer);
    // Seek to frame 10: the buffer must start at the in-GOP offset (10/30s)
    // with the timeline anchored to that frame's media time.
    p.scheduleGop(bytes, 0, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-0",
      playbackFrame: 10,
    });
    // Next GOP at frame 30 (media 1s): must land exactly where the current
    // buffer ends — 0.6667s (1s span − 0.3333s offset), NOT 1.0s (which a
    // double-advanced epoch would produce, leaving a 0.3333s gap).
    p.scheduleGop(bytes, 30, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-1",
    });

    expect(createdSources[0].start.mock.calls[0][0]).toBe(0);
    expect(createdSources[0].start.mock.calls[0][1]).toBeCloseTo(10 / 30, 4);
    expect(createdSources[1].start.mock.calls[0][0]).toBeCloseTo(2 / 3, 4);
    expect(createdSources[1].start.mock.calls[0][1]).toBe(0);
  });

  it("does not schedule a GOP twice and resets the timeline on seek", () => {
    const p = new AudioPlayer();
    const gop = new Float32Array(2 * 48);
    const bytes = new Uint8Array(gop.buffer);
    p.scheduleGop(bytes, 0, timelineHeader, { sampleRate: 48_000, channels: 2, audioKey: "gop" });
    p.scheduleGop(bytes, 0, timelineHeader, { sampleRate: 48_000, channels: 2, audioKey: "gop" });
    expect(createdSources).toHaveLength(1);
    p.resetTimeline();
    p.scheduleGop(bytes, 0, timelineHeader, { sampleRate: 48_000, channels: 2, audioKey: "gop-after-seek" });
    expect(createdSources).toHaveLength(2);
  });

  // ── Regressions: the dedup guard must outlive the source ──────────────
  //
  // `onended` deletes the key from `_scheduledSources`, so the guard above
  // only holds while the source is still playing. The players re-offer the
  // *current* GOP on every play press and on every 500 ms hidden-tab tick,
  // so a GOP whose source has already finished gets scheduled a second
  // time — with a media start far in the past.

  it("ignores a GOP re-offered after its source has ended", () => {
    const p = new AudioPlayer();
    const gop = new Float32Array(2 * 48_000); // 1s stereo
    const bytes = new Uint8Array(gop.buffer);
    p.scheduleGop(bytes, 0, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-0",
    });
    // GOP 0 spans media 0..1s. Let it play out and end.
    audioCtx.currentTime = 1.0;
    (createdSources[0] as unknown as { onended?: () => void }).onended?.();
    // A play press / keep-alive tick re-offers the same, already-played GOP.
    p.scheduleGop(bytes, 0, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-0",
    });
    expect(createdSources).toHaveLength(1);
  });

  it("a GOP re-offered after its source has ended does not move the epoch", () => {
    const p = new AudioPlayer();
    const gop = new Float32Array(2 * 48_000); // 1s stereo
    const bytes = new Uint8Array(gop.buffer);
    p.scheduleGop(bytes, 0, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-0",
    });
    audioCtx.currentTime = 1.0;
    (createdSources[0] as unknown as { onended?: () => void }).onended?.();
    p.scheduleGop(bytes, 0, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-0",
    });
    // Epoch is still 0, so the audio clock still reads media 1.0 at ctx 1.0.
    // A stale re-schedule that slid the epoch by its 1s lateness would make
    // mediaPosition read 0 here, and would push GOP 1 a full second late.
    expect(p.mediaPosition).toBe(1.0);
    p.scheduleGop(bytes, 30, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-1",
    });
    expect(createdSources[createdSources.length - 1].start).toHaveBeenCalledWith(1.0, 0);
  });

  it("requests a context at the content's PCM rate so buffers are not resampled", () => {
    const p = new AudioPlayer();
    const gop = new Float32Array(2 * 48);
    p.scheduleGop(new Uint8Array(gop.buffer), 0, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-0",
    });
    expect(ctxOptions[0]).toEqual({ sampleRate: 48_000 });
    expect(p.timelineDiagnostics.rateMismatch).toBe(false);
  });

  it("falls back to the device rate when the engine rejects an explicit rate", () => {
    rejectExplicitRate = true;
    const p = new AudioPlayer();
    const gop = new Float32Array(2 * 48);
    // Must still schedule (and still play) on an engine that has no
    // constructor option — just without the sample-exact guarantee.
    p.scheduleGop(new Uint8Array(gop.buffer), 0, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-0",
    });
    expect(createdSources).toHaveLength(1);
    const d = p.timelineDiagnostics;
    expect(d.ctxSampleRate).toBe(44_100);
    expect(d.rateMismatch).toBe(true);
  });

  it("reports a zero boundary residual when GOP lengths tile the timeline", () => {
    const p = new AudioPlayer();
    // 30 fps, 48 kHz → exactly 1600 samples per frame; a 30-frame GOP is 1s.
    const gop = new Float32Array(2 * 48_000);
    const bytes = new Uint8Array(gop.buffer);
    for (let k = 0; k < 3; k++) {
      p.scheduleGop(bytes, k * 30, timelineHeader, {
        sampleRate: 48_000,
        channels: 2,
        audioKey: `gop-${k}`,
      });
    }
    const d = p.timelineDiagnostics;
    expect(d.scheduled).toBe(3);
    expect(d.worstBoundaryResidual).toBeCloseTo(0, 9);
    expect(d.epochShiftTotal).toBe(0);
    expect(d.pastDrops).toBe(0);
  });

  it("counts a duplicate offer without scheduling or shifting the epoch", () => {
    const p = new AudioPlayer();
    const gop = new Float32Array(2 * 48_000);
    const bytes = new Uint8Array(gop.buffer);
    p.scheduleGop(bytes, 0, timelineHeader, {
      sampleRate: 48_000, channels: 2, audioKey: "gop-0",
    });
    audioCtx.currentTime = 0.5;
    p.scheduleGop(bytes, 0, timelineHeader, {
      sampleRate: 48_000, channels: 2, audioKey: "gop-0",
    });
    const d = p.timelineDiagnostics;
    expect(d.duplicateDrops).toBe(1);
    expect(d.scheduled).toBe(1);
    expect(d.epochShiftTotal).toBe(0);
  });

  it("anchoring on a GOP that starts after the playback frame keeps it in the future", () => {
    const p = new AudioPlayer();
    const gop = new Float32Array(2 * 48_000); // 1s stereo
    const bytes = new Uint8Array(gop.buffer);
    // The video is at frame 10, but the only audio available is the NEXT
    // GOP (frame 30) — its own GOP's decode failed or was already consumed.
    // Anchoring on the future GOP would start it immediately and silence
    // frames 10..30; it must instead land where the video will reach it.
    p.scheduleGop(bytes, 30, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-1",
      playbackFrame: 10,
    });
    expect(createdSources).toHaveLength(1);
    // frame 30 − frame 10 = 20 frames at 30 fps = 2/3 s from now.
    expect(createdSources[0].start.mock.calls[0][0]).toBeCloseTo(2 / 3, 4);
    expect(createdSources[0].start.mock.calls[0][1]).toBe(0);
    // And the audio clock must report the video's position, not the GOP's.
    expect(p.mediaPosition).toBeCloseTo(10 / 30, 4);
  });
});

describe("planar PCM from WASM", () => {
  it("copies each channel as one contiguous run, no de-interleaving", () => {
    const p = new AudioPlayer();
    // PLANAR layout: channel 0's three samples, then channel 1's three.
    const planar = new Float32Array([0.1, 0.2, 0.3, -0.1, -0.2, -0.3]);
    p.scheduleGop(new Uint8Array(planar.buffer), 0, timelineHeader, {
      sampleRate: 48_000,
      channels: 2,
      audioKey: "gop-0",
    });

    expect(audioCtx.createBuffer).toHaveBeenCalledWith(2, 3, 48_000);
    expect(audioCtx.decodeAudioData).not.toHaveBeenCalled();
    const buf = createdBuffers[createdBuffers.length - 1];
    // Each channel must receive its own plane verbatim. If the layout were
    // still interleaved, channel 0 would read [0.1, 0.3, -0.2].
    expect(buf.getChannelData(0)).toBeCloseToArray([0.1, 0.2, 0.3]);
    expect(buf.getChannelData(1)).toBeCloseToArray([-0.1, -0.2, -0.3]);
  });

  it("handles mono without treating the single plane as interleaved", () => {
    const p = new AudioPlayer();
    const planar = new Float32Array([0.5, 0.25, -0.25, -0.5]);
    p.scheduleGop(new Uint8Array(planar.buffer), 0, timelineHeader, {
      sampleRate: 48_000,
      channels: 1,
      audioKey: "mono",
    });
    expect(audioCtx.createBuffer).toHaveBeenCalledWith(1, 4, 48_000);
    const buf = createdBuffers[createdBuffers.length - 1];
    // Exactly representable in f32, so equality is safe here.
    expect(Array.from(buf.getChannelData(0))).toEqual([0.5, 0.25, -0.25, -0.5]);
  });

  it("never routes PCM through the browser container decoder", () => {
    const p = new AudioPlayer();
    const gop = new Float32Array(2 * 48);
    for (let k = 0; k < 2; k++) {
      p.scheduleGop(new Uint8Array(gop.buffer), k * 30, timelineHeader, {
        sampleRate: 48_000,
        channels: 2,
        audioKey: `gop-${k}`,
      });
    }
    expect(audioCtx.decodeAudioData).not.toHaveBeenCalled();
    expect(audioCtx.createBufferSource).toHaveBeenCalledTimes(2);
  });
});

describe("AudioContext suspended", () => {
  it("calls resume() when context is suspended before early-return check", async () => {
    audioCtx.state = "suspended";
    const p = new AudioPlayer();
    const bytes = new Uint8Array(10);

    p.play(bytes);
    expect(audioCtx.resume).toHaveBeenCalledTimes(1);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// pause / resume (OPUS-REVIEW finding 3 — pausing the video must stop audio)
// ═══════════════════════════════════════════════════════════════════════

describe("pause / resume", () => {
  it("pause() suspends the AudioContext", async () => {
    const p = new AudioPlayer();
    const bytes = new Uint8Array(10);
    p.play(bytes);
    await flushMicrotasks();

    p.pause();
    expect(audioCtx.suspend).toHaveBeenCalledTimes(1);
    // The running source is left in place for a synced resume.
    expect(audioCtx.createBufferSource).toHaveBeenCalledTimes(1);
  });

  it("pause() before audio ever started is a no-op", () => {
    const p = new AudioPlayer();
    expect(() => p.pause()).not.toThrow();
    expect(audioCtx.suspend).not.toHaveBeenCalled();
    expect(audioCtx.resume).not.toHaveBeenCalled();
  });

  it("resume() resumes a suspended context", async () => {
    const p = new AudioPlayer();
    const bytes = new Uint8Array(10);
    p.play(bytes);
    await flushMicrotasks();

    p.pause();
    expect(audioCtx.suspend).toHaveBeenCalledTimes(1);
    p.resume();
    expect(audioCtx.resume).toHaveBeenCalledTimes(1);
  });

  it("resume() before audio ever started is a no-op", () => {
    const p = new AudioPlayer();
    expect(() => p.resume()).not.toThrow();
    expect(audioCtx.resume).not.toHaveBeenCalled();
  });

  it("play() after pause() still auto-resumes the context", async () => {
    const p = new AudioPlayer();
    const bytes = new Uint8Array(10);
    p.play(bytes);
    await flushMicrotasks();

    p.pause();
    expect(audioCtx.suspend).toHaveBeenCalledTimes(1);
    p.play(bytes);
    expect(audioCtx.resume).toHaveBeenCalled();
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Edge cases
// ═══════════════════════════════════════════════════════════════════════

describe("edge cases", () => {
  it("play then close then play again re-creates AudioContext", async () => {
    const p = new AudioPlayer();
    const bytes = new Uint8Array(10);

    p.play(bytes);
    await flushMicrotasks();
    p.close();
    expect(audioCtx.close).toHaveBeenCalledTimes(1);

    // Stub a fresh AudioContext for the second play.
    const audioCtx2 = new MockAudioContext();
    vi.stubGlobal(
      "AudioContext",
      vi.fn(function () { return audioCtx2 as unknown as AudioContext; }),
    );

    const bytes2 = new Uint8Array(20);
    p.play(bytes2);
    await flushMicrotasks();

    // After close+re-play, a new AudioContext should be created.
    expect(audioCtx2.decodeAudioData).toHaveBeenCalledTimes(1);
    expect(audioCtx2.createBufferSource).toHaveBeenCalledTimes(1);
  });

  it("handles empty Uint8Array gracefully", () => {
    const p = new AudioPlayer();
    const empty = new Uint8Array(0);
    expect(() => p.play(empty)).not.toThrow();
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Throttled playback — slow frame loop must not thrash the audio source
// ═══════════════════════════════════════════════════════════════════════

describe("throttled playback", () => {
  it("does not restart the source once per frame when frames are slow", async () => {
    const player = new AudioPlayer();
    const bytes = new Uint8Array([1, 2, 3, 4]);

    // 20x CPU throttle: the frame loop delivers a frame every ~120 ms, well
    // past the 50 ms sequential-playback window. Every call is then
    // misclassified as a seek and tears down / restarts the source.
    for (let frame = 0; frame < 10; frame++) {
      player.play(bytes, frame * 0.02, { sequential: true });
      await flushMicrotasks();
      vi.advanceTimersByTime(120);
    }

    expect(createdSources.length).toBe(1);
  });

  it("still switches source at a GOP boundary while sequential", async () => {
    const player = new AudioPlayer();
    const gop0 = new Uint8Array([1, 2, 3, 4]);
    const gop1 = new Uint8Array([5, 6, 7, 8, 9]);

    player.play(gop0, 0, { sequential: true });
    await flushMicrotasks();
    vi.advanceTimersByTime(120);

    // New GOP: different bytes must start a new source even though the
    // caller says it is playing sequentially.
    player.play(gop1, 0, { sequential: true });
    await flushMicrotasks();

    expect(createdSources.length).toBe(2);
  });

  it("still restarts on a seek, which does not set sequential", async () => {
    const player = new AudioPlayer();
    const bytes = new Uint8Array([1, 2, 3, 4]);

    player.play(bytes, 0, { sequential: true });
    await flushMicrotasks();
    vi.advanceTimersByTime(120);

    // seekTo() leaves `sequential` at its default, so the 50 ms fallback
    // applies and the source restarts at the new offset.
    player.play(bytes, 5.0);
    await flushMicrotasks();

    expect(createdSources.length).toBe(2);
    expect(createdSources[1].start).toHaveBeenCalledWith(expect.any(Number), 5.0);
  });
});
