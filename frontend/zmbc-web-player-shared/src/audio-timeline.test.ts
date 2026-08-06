/**
 * @vitest-environment jsdom
 *
 * Unit tests for `AudioTimeline` — the audio-playback layer extracted from the
 * two player views (`OPUS-REVIEW.md` R1).
 *
 * The point of the extraction is that this logic now has ONE implementation, so
 * these tests are the first coverage it has ever had: previously each behaviour
 * existed twice and was tested through neither view.
 */
import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { AudioTimeline, type AudioTimelineHost } from "./audio-timeline";
import type { HeaderInfo } from "./decoder";

const header = (audioCodec = 3): HeaderInfo =>
  ({
    width: 320,
    height: 200,
    framerate_num: 30,
    framerate_den: 1,
    pixel_format: 0x20,
    compression: 1,
    audio_codec: audioCodec,
    audio_channels: 2,
    audio_sample_rate: 48_000,
    audio_bits_per_sample: 16,
    flags: 0,
    frame_count: 300,
    display_aspect_ratio: 0,
  }) as HeaderInfo;

/** Minimal stand-in for the bits of `Decoder` the timeline reads. */
function makeDecoder(over: Partial<Record<string, unknown>> = {}) {
  return {
    audioGeneration: 0,
    lastAudio: null as Uint8Array | null,
    lastAudioPcm: false,
    lastAudioSampleRate: 0,
    lastAudioChannels: 0,
    lastAudioStartFrame: 0,
    frameCount: 300,
    streaming: true,
    refreshPrefetch: vi.fn(),
    ...over,
  };
}

interface Harness {
  timeline: AudioTimeline;
  host: { decoder: any; header: HeaderInfo | null; currentFrame: number; playing: boolean };
  resumed: () => number;
  requested: number[];
  scheduled: any[];
}

function harness(opts: { header?: HeaderInfo | null; playing?: boolean; decoder?: any } = {}): Harness {
  const state = {
    decoder: opts.decoder ?? makeDecoder(),
    header: opts.header === undefined ? header() : opts.header,
    currentFrame: 0,
    playing: opts.playing ?? true,
  };
  let resumeCount = 0;
  const requested: number[] = [];
  const host: AudioTimelineHost = {
    get decoder() {
      return state.decoder;
    },
    get header() {
      return state.header;
    },
    get currentFrame() {
      return state.currentFrame;
    },
    get playing() {
      return state.playing;
    },
    resumePlayLoop: () => {
      resumeCount++;
    },
    requestFrame: (f) => requested.push(f),
  };
  const timeline = new AudioTimeline(host);
  const scheduled: any[] = [];
  // Intercept the Web Audio side; scheduling itself is covered by
  // audio-player.test.ts.
  vi.spyOn(timeline.audio, "scheduleGop").mockImplementation(
    (bytes: Uint8Array, startFrame: number, _h: HeaderInfo, o: any) => {
      scheduled.push({ startFrame, bytes, ...o });
    },
  );
  return { timeline, host: state, resumed: () => resumeCount, requested, scheduled };
}

const pcm = (startFrame: number, generation = 0) => ({
  bytes: new Uint8Array(8),
  startFrame,
  sampleRate: 48_000,
  channels: 2,
  generation,
});

/** Deliver audio the way the real decoder does: its `lastAudio*` fields are
 *  populated by the same decode that fires the callback. This matters because
 *  `drain()` clears the pending map *before* the gate is re-checked (the
 *  original players did the same), so the gate release reads decoder state, not
 *  the queue. A mock that fires the callback while claiming no audio would
 *  wrongly look like a stuck gate. */
function deliver(h: Harness, startFrame: number, generation = 0): void {
  h.host.decoder.lastAudioPcm = true;
  h.host.decoder.lastAudio = new Uint8Array(8);
  h.host.decoder.lastAudioSampleRate = 48_000;
  h.host.decoder.lastAudioChannels = 2;
  h.host.decoder.lastAudioStartFrame = startFrame;
  h.timeline.onAudioReady(pcm(startFrame, generation));
}

beforeEach(() => vi.useFakeTimers());
afterEach(() => vi.useRealTimers());

describe("startup gate", () => {
  it("does not open when the file has no audio track", () => {
    const h = harness({ header: header(0) });
    h.timeline.openGate();
    expect(h.timeline.waitingForAudio).toBe(false);
  });

  it("does not open when audio for the current frame is already available", () => {
    const h = harness({
      decoder: makeDecoder({
        lastAudioPcm: true,
        lastAudio: new Uint8Array(4),
        lastAudioStartFrame: 0,
      }),
    });
    h.timeline.openGate();
    expect(h.timeline.waitingForAudio).toBe(false);
  });

  it("opens when audio is missing and releases when it arrives", () => {
    const h = harness();
    h.timeline.openGate();
    expect(h.timeline.waitingForAudio).toBe(true);

    deliver(h, 0);
    expect(h.timeline.waitingForAudio).toBe(false);
    expect(h.resumed()).toBe(1);
  });

  it("force-releases on timeout so a silent track cannot freeze playback", () => {
    const h = harness();
    h.timeline.openGate();
    expect(h.timeline.waitingForAudio).toBe(true);

    vi.advanceTimersByTime(AudioTimeline.AUDIO_START_GATE_MS);
    expect(h.timeline.waitingForAudio).toBe(false);
    expect(h.resumed()).toBe(1);
  });

  it("cancels the timeout when released early, so it cannot resume twice", () => {
    const h = harness();
    h.timeline.openGate();
    deliver(h, 0);
    expect(h.resumed()).toBe(1);

    vi.advanceTimersByTime(AudioTimeline.AUDIO_START_GATE_MS * 2);
    expect(h.resumed()).toBe(1);
  });

  it("stays shut while paused — the gate only gates playback", () => {
    const h = harness({ playing: false });
    h.timeline.openGate();
    h.timeline.onAudioReady(pcm(0));
    // Not playing, so nothing to resume; the audio is queued for later.
    expect(h.resumed()).toBe(0);
    expect(h.scheduled).toHaveLength(0);
  });
});

describe("pending PCM", () => {
  it("drains in start-frame order regardless of arrival order", () => {
    const h = harness({ playing: false });
    h.timeline.onAudioReady(pcm(60));
    h.timeline.onAudioReady(pcm(0));
    h.timeline.onAudioReady(pcm(30));

    h.timeline.drain();
    expect(h.scheduled.map((s) => s.startFrame)).toEqual([0, 30, 60]);
  });

  it("schedules immediately while playing, without waiting for a drain", () => {
    const h = harness();
    h.timeline.onAudioReady(pcm(0));
    expect(h.scheduled.map((s) => s.startFrame)).toEqual([0]);
  });

  it("ignores audio from a superseded generation", () => {
    const h = harness();
    h.host.decoder.audioGeneration = 2;
    h.timeline.onAudioReady(pcm(0, 1)); // stale: a seek has happened
    expect(h.scheduled).toHaveLength(0);
  });

  it("drains at most once — a second drain has nothing left", () => {
    const h = harness({ playing: false });
    h.timeline.onAudioReady(pcm(0));
    h.timeline.drain();
    h.timeline.drain();
    expect(h.scheduled).toHaveLength(1);
  });

  it("clearPending drops queued GOPs so a seek cannot replay them", () => {
    const h = harness({ playing: false });
    h.timeline.onAudioReady(pcm(0));
    h.timeline.clearPending();
    h.timeline.drain();
    expect(h.scheduled).toHaveLength(0);
  });

  it("passes the current playback frame so a mid-GOP start anchors correctly", () => {
    const h = harness({ playing: false });
    h.host.currentFrame = 17;
    h.timeline.onAudioReady(pcm(0));
    h.timeline.drain();
    expect(h.scheduled[0].playbackFrame).toBe(17);
  });
});

describe("currentGopAudioAvailable", () => {
  it("is true for a file with no audio (nothing is owed)", () => {
    expect(harness({ header: header(0) }).timeline.currentGopAudioAvailable()).toBe(true);
  });

  it("is false when the decoder's audio starts after the current frame", () => {
    const h = harness({
      decoder: makeDecoder({
        lastAudioPcm: true,
        lastAudio: new Uint8Array(4),
        lastAudioStartFrame: 60,
      }),
    });
    h.host.currentFrame = 10;
    expect(h.timeline.currentGopAudioAvailable()).toBe(false);
  });

  it("finds audio still sitting in the pending map", () => {
    // Decode-ahead can replace `lastAudio` with a FUTURE GOP before the
    // current one is scheduled; the pending map is the fallback.
    const h = harness({
      playing: false,
      decoder: makeDecoder({
        lastAudioPcm: true,
        lastAudio: new Uint8Array(4),
        lastAudioStartFrame: 60,
      }),
    });
    h.host.currentFrame = 10;
    h.timeline.onAudioReady(pcm(0));
    expect(h.timeline.currentGopAudioAvailable()).toBe(true);
  });
});

describe("hidden-tab keep-alive", () => {
  it("reports the frame the audio clock has reached, without rendering it", () => {
    const h = harness();
    vi.spyOn(h.timeline.audio, "mediaPosition", "get").mockReturnValue(2.0);
    // 30 fps × 2.0 s = frame 60.
    expect(h.timeline.backgroundTick()).toBe(60);
    // Rendering is the host's job — see the class docs.
    expect(h.requested).toEqual([]);
  });

  it("returns null when the audio clock has not passed the current frame", () => {
    const h = harness();
    h.host.currentFrame = 60;
    vi.spyOn(h.timeline.audio, "mediaPosition", "get").mockReturnValue(2.0);
    expect(h.timeline.backgroundTick()).toBeNull();
  });

  it("keeps the decode chain warm even with no audio clock", () => {
    const h = harness();
    vi.spyOn(h.timeline.audio, "mediaPosition", "get").mockReturnValue(null);
    expect(h.timeline.backgroundTick()).toBeNull();
    expect(h.host.decoder.refreshPrefetch).toHaveBeenCalled();
  });

  it("drives the host through the interval once started", () => {
    const h = harness();
    vi.spyOn(h.timeline.audio, "mediaPosition", "get").mockReturnValue(1.0);
    h.timeline.startBackground();
    vi.advanceTimersByTime(AudioTimeline.BG_KEEPALIVE_MS);
    expect(h.requested).toEqual([30]);
    h.timeline.stopBackground();
    vi.advanceTimersByTime(AudioTimeline.BG_KEEPALIVE_MS * 3);
    expect(h.requested).toEqual([30]);
  });

  it("stops itself when playback stops", () => {
    const h = harness();
    h.timeline.startBackground();
    h.host.playing = false;
    vi.advanceTimersByTime(AudioTimeline.BG_KEEPALIVE_MS * 3);
    expect(h.requested).toEqual([]);
  });

  it("stops at end of stream — nothing left to decode or schedule", () => {
    const h = harness();
    h.host.decoder.frameCount = 100;
    h.host.currentFrame = 99;
    vi.spyOn(h.timeline.audio, "mediaPosition", "get").mockReturnValue(1000);
    h.timeline.startBackground();
    h.timeline.backgroundTick();
    // The interval is now cancelled, so no further ticks fire.
    const before = h.requested.length;
    vi.advanceTimersByTime(AudioTimeline.BG_KEEPALIVE_MS * 3);
    expect(h.requested.length).toBe(before);
  });

  it("startBackground is idempotent — no double interval", () => {
    const h = harness();
    vi.spyOn(h.timeline.audio, "mediaPosition", "get").mockReturnValue(1.0);
    h.timeline.startBackground();
    h.timeline.startBackground();
    vi.advanceTimersByTime(AudioTimeline.BG_KEEPALIVE_MS);
    expect(h.requested).toHaveLength(1);
  });

  it("does not start before a file is loaded", () => {
    const h = harness({ header: null });
    h.timeline.startBackground();
    vi.advanceTimersByTime(AudioTimeline.BG_KEEPALIVE_MS * 3);
    expect(h.requested).toEqual([]);
  });
});

describe("reset and destroy", () => {
  it("reset re-anchors the timeline and drops queued GOPs", () => {
    const h = harness({ playing: false });
    const resetSpy = vi.spyOn(h.timeline.audio, "resetTimeline");
    h.timeline.onAudioReady(pcm(0));
    h.timeline.reset();
    h.timeline.drain();
    expect(resetSpy).toHaveBeenCalled();
    expect(h.scheduled).toHaveLength(0);
  });

  it("destroy stops the keep-alive, clears the gate and closes the context", () => {
    const h = harness();
    const closeSpy = vi.spyOn(h.timeline.audio, "close");
    h.timeline.openGate();
    h.timeline.startBackground();

    h.timeline.destroy();

    expect(h.timeline.waitingForAudio).toBe(false);
    expect(closeSpy).toHaveBeenCalled();
    vi.advanceTimersByTime(AudioTimeline.BG_KEEPALIVE_MS * 3);
    expect(h.requested).toEqual([]);
    // And the gate timeout cannot fire after teardown.
    vi.advanceTimersByTime(AudioTimeline.AUDIO_START_GATE_MS);
    expect(h.resumed()).toBe(0);
  });
});
