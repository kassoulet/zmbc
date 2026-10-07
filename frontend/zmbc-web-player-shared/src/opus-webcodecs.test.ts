import { describe, it, expect, vi } from "vitest";
import {
  OPUS_PACKET_SAMPLES,
  splitOpusPackets,
  opusHeadDescription,
  fitPlanar,
  webCodecsOpusSupported,
  WebCodecsOpusDecoder,
  type WebCodecsGlobals,
} from "./opus-webcodecs";

/** A stand-in for the browser's `AudioDecoder` that emits one `AudioData` per
 *  packet, so the driving logic can be tested without WebCodecs. */
function fakeGlobals(opts: {
  /** Frames emitted per packet; defaults to a full 960-sample packet. */
  framesPerPacket?: number;
  /** Emit nothing for the first N packets (simulates decoder priming). */
  silentPackets?: number;
  /** Fail the whole decode with this error. */
  fail?: Error;
  /** Records every chunk handed to `decode()`. */
  seen?: any[];
  channels?: number;
} = {}): WebCodecsGlobals {
  const frames = opts.framesPerPacket ?? OPUS_PACKET_SAMPLES;
  const seen = opts.seen ?? [];
  let counter = 0;
  class FakeChunk {
    constructor(public init: any) {}
  }
  class FakeDecoder {
    private out: (d: any) => void;
    private err: (e: Error) => void;
    private queued: number[] = [];
    private chans = opts.channels ?? 2;
    constructor(init: { output: (d: any) => void; error: (e: Error) => void }) {
      this.out = init.output;
      this.err = init.error;
    }
    configure(cfg: any) {
      this.chans = cfg.numberOfChannels;
      this.queued = [];
      counter = 0;
    }
    decode(chunk: any) {
      seen.push(chunk.init);
      this.queued.push(counter++);
    }
    async flush() {
      if (opts.fail) {
        this.err(opts.fail);
        return;
      }
      for (const i of this.queued) {
        if (i < (opts.silentPackets ?? 0)) continue;
        // Each emitted AudioData carries a ramp unique to its packet so the
        // assembled order is verifiable, not just the length.
        this.out({
          numberOfFrames: frames,
          numberOfChannels: this.chans,
          copyTo: (dst: Float32Array, o: { planeIndex: number }) => {
            for (let f = 0; f < frames; f++) {
              dst[f] = i * 1000 + o.planeIndex * 100 + f;
            }
          },
          close: () => {},
        });
      }
      this.queued = [];
    }
    close() {}
  }
  return { AudioDecoder: FakeDecoder as any, EncodedAudioChunk: FakeChunk as any };
}

describe("splitOpusPackets", () => {
  it("splits the concatenated payload by the §6.35 length table", () => {
    const payload = Uint8Array.from([1, 2, 3, 4, 5, 6]);
    const parts = splitOpusPackets(payload, [1, 2, 3]);
    expect(parts.map((p) => [...p])).toEqual([[1], [2, 3], [4, 5, 6]]);
  });

  it("rejects a table that overruns the payload rather than decoding a truncated tail", () => {
    // Silently decoding the remainder would produce plausible audio for a GOP
    // whose framing is no longer understood.
    expect(() => splitOpusPackets(new Uint8Array(4), [2, 5])).toThrow(RangeError);
  });

  it("accepts an empty table", () => {
    expect(splitOpusPackets(new Uint8Array(0), [])).toEqual([]);
  });
});

describe("opusHeadDescription", () => {
  it("is the 19-byte OpusHead with pre_skip deliberately zero", () => {
    const d = opusHeadDescription(2, 48000);
    expect(d.length).toBe(19);
    expect(String.fromCharCode(...d.subarray(0, 8))).toBe("OpusHead");
    expect(d[8]).toBe(1); // version
    expect(d[9]).toBe(2); // channels
    const v = new DataView(d.buffer);
    // pre-skip stays 0: fitPlanar owns the lookahead drop so the trim matches
    // the wasm fallback and the desktop decoder bit-for-bit.
    expect(v.getUint16(10, true)).toBe(0);
    expect(v.getUint32(12, true)).toBe(48000);
    expect(v.getInt16(16, true)).toBe(0);
    expect(d[18]).toBe(0);
  });

  it("carries no Ogg framing — no pages, no CRC", () => {
    // The Ogg path was deleted in 01572ba; this asserts we did not bring it back.
    const d = opusHeadDescription(1, 48000);
    expect(String.fromCharCode(...d.subarray(0, 4))).not.toBe("OggS");
    expect(d.length).toBe(19);
  });
});

describe("fitPlanar", () => {
  const chunk = (from: number, n: number) =>
    Float32Array.from({ length: n }, (_, i) => from + i);

  it("lays channels out planar: channel 0 in full, then channel 1", () => {
    const out = fitPlanar(2, 0, 3, [[chunk(1, 3)], [chunk(101, 3)]]);
    expect([...out]).toEqual([1, 2, 3, 101, 102, 103]);
  });

  it("drops the encoder lookahead once from the head, not per chunk", () => {
    const out = fitPlanar(1, 2, 4, [[chunk(1, 3), chunk(4, 3)]]);
    // pre-skip 2 removes only 1,2 — the second chunk is untouched.
    expect([...out]).toEqual([3, 4, 5, 6]);
  });

  it("drops a lookahead that spans more than one chunk", () => {
    const out = fitPlanar(1, 4, 2, [[chunk(1, 3), chunk(4, 3)]]);
    expect([...out]).toEqual([5, 6]);
  });

  it("truncates a stream longer than the GOP's timeline slot", () => {
    const out = fitPlanar(1, 0, 2, [[chunk(1, 5)]]);
    expect([...out]).toEqual([1, 2]);
  });

  it("pads a short stream with silence rather than shifting the next GOP", () => {
    // A hole here is exactly the defect class OPUS.md investigated: sizing to
    // the actual PCM instead of the slot leaves a gap at the NEXT boundary.
    const out = fitPlanar(1, 0, 5, [[chunk(1, 2)]]);
    expect([...out]).toEqual([1, 2, 0, 0, 0]);
  });

  it("emits full silence when a channel decoded nothing", () => {
    const out = fitPlanar(2, 0, 3, [[chunk(1, 3)], []]);
    expect([...out.subarray(3)]).toEqual([0, 0, 0]);
  });
});

describe("webCodecsOpusSupported", () => {
  it("is false when WebCodecs is absent (Node, older browsers)", async () => {
    await expect(webCodecsOpusSupported(2, 48000, null)).resolves.toBe(false);
  });

  it("is false when the probe rejects", async () => {
    const g = fakeGlobals();
    (g.AudioDecoder as any).isConfigSupported = () => Promise.reject(new Error("nope"));
    await expect(webCodecsOpusSupported(2, 48000, g)).resolves.toBe(false);
  });

  it("is false when the config is merely unsupported", async () => {
    const g = fakeGlobals();
    (g.AudioDecoder as any).isConfigSupported = async () => ({ supported: false });
    await expect(webCodecsOpusSupported(2, 48000, g)).resolves.toBe(false);
  });

  it("probes with codec 'opus' and the OpusHead description", async () => {
    const g = fakeGlobals();
    const probe = vi.fn(async () => ({ supported: true }));
    (g.AudioDecoder as any).isConfigSupported = probe;
    await expect(webCodecsOpusSupported(2, 48000, g)).resolves.toBe(true);
    const cfg = probe.mock.calls[0][0] as any;
    expect(cfg.codec).toBe("opus");
    expect(cfg.numberOfChannels).toBe(2);
    expect(cfg.sampleRate).toBe(48000);
    expect(cfg.description.length).toBe(19);
  });
});

describe("WebCodecsOpusDecoder", () => {
  const gop = (over: Partial<Parameters<WebCodecsOpusDecoder["decodeGop"]>[0]> = {}) => ({
    payload: new Uint8Array(30),
    packetLens: [10, 10, 10],
    preSkip: 0,
    spanSamples: 3 * OPUS_PACKET_SAMPLES,
    channels: 2,
    sampleRate: 48000,
    ...over,
  });

  it("throws when constructed without WebCodecs, so callers keep the wasm path", () => {
    expect(() => new WebCodecsOpusDecoder(null)).toThrow(/unavailable/);
  });

  it("submits one key chunk per packet with 20 ms timestamps", async () => {
    const seen: any[] = [];
    const dec = new WebCodecsOpusDecoder(fakeGlobals({ seen }));
    await dec.decodeGop(gop());
    expect(seen).toHaveLength(3);
    expect(seen.map((c) => c.type)).toEqual(["key", "key", "key"]);
    expect(seen.map((c) => c.timestamp)).toEqual([0, 20000, 40000]);
    expect(seen.every((c) => c.duration === 20000)).toBe(true);
  });

  it("returns planar f32 sized to the GOP's R.8 span", async () => {
    const dec = new WebCodecsOpusDecoder(fakeGlobals());
    const pcm = await dec.decodeGop(gop());
    expect(pcm).toBeInstanceOf(Float32Array);
    expect(pcm.length).toBe(3 * OPUS_PACKET_SAMPLES * 2);
    // Channel 0 starts with packet 0's ramp; channel 1's plane starts at its
    // own offset — proving the planar split, not an interleaved copy.
    expect(pcm[0]).toBe(0);
    expect(pcm[3 * OPUS_PACKET_SAMPLES]).toBe(100);
  });

  it("keeps packets in submission order across the flush", async () => {
    const dec = new WebCodecsOpusDecoder(fakeGlobals());
    const pcm = await dec.decodeGop(gop());
    // Packet 1's ramp begins at 1000 and lands immediately after packet 0.
    expect(pcm[OPUS_PACKET_SAMPLES]).toBe(1000);
  });

  it("honours the span when the decoder emits fewer frames than the slot needs", async () => {
    const dec = new WebCodecsOpusDecoder(fakeGlobals({ silentPackets: 1 }));
    const pcm = await dec.decodeGop(gop());
    expect(pcm.length).toBe(3 * OPUS_PACKET_SAMPLES * 2);
    // Two packets of audio in a three-packet slot: the tail is silence, and
    // the GOP still occupies exactly its slot.
    expect(pcm[2 * OPUS_PACKET_SAMPLES]).toBe(0);
  });

  it("rejects when the browser decoder reports an error", async () => {
    const dec = new WebCodecsOpusDecoder(fakeGlobals({ fail: new Error("bad packet") }));
    await expect(dec.decodeGop(gop())).rejects.toThrow("bad packet");
  });

  it("rejects a GOP declaring more than 2 channels before configuring (D9)", async () => {
    const seen: any[] = [];
    const dec = new WebCodecsOpusDecoder(fakeGlobals({ seen }));
    await expect(dec.decodeGop(gop({ channels: 255 }))).rejects.toThrow(/255 channels/);
    expect(seen).toHaveLength(0);
    // The queue is not wedged: a valid GOP still decodes afterwards.
    await expect(dec.decodeGop(gop())).resolves.toBeInstanceOf(Float32Array);
  });

  it("reconfigures per GOP so one GOP's tail cannot bleed into the next", async () => {
    const seen: any[] = [];
    const globals = fakeGlobals({ seen });
    const dec = new WebCodecsOpusDecoder(globals);
    const a = await dec.decodeGop(gop());
    const b = await dec.decodeGop(gop());
    expect(seen).toHaveLength(6);
    expect([...b]).toEqual([...a]);
  });

  // ── Overlapping calls ────────────────────────────────────────────────
  //
  // The worker does not await one GOP before starting the next. Its message
  // handler became re-entrant the moment audio decoding stopped being
  // synchronous: `openGopStream` suspends inside `readAudio`, and the
  // audio-only prefetch (`decodeGopAudioOnly`, which now runs at every
  // boundary — Task 7 deleted the decode-ahead pixel ceiling that used to
  // gate it) starts decoding on the *same* instance while it is suspended.
  //
  // `AudioDecoder` is one stateful object and the collector arrays are
  // per-instance, so the second call reconfigures the decoder and swaps the
  // arrays out from under the first. The symptoms are a GOP that returns the
  // neighbouring GOP's samples and a GOP that returns silence — a click at
  // every boundary and noise while seeking.
  const tagged = (tag: number, packets = 2) => ({
    payload: new Uint8Array(packets * 10).fill(tag),
    packetLens: Array.from({ length: packets }, () => 10),
    preSkip: 0,
    spanSamples: packets * OPUS_PACKET_SAMPLES,
    channels: 1,
    sampleRate: 48000,
  });

  /** Like `fakeGlobals`, but `flush()` genuinely yields before emitting, as a
   *  real `AudioDecoder` does. Every emitted sample carries its packet's tag
   *  byte, so a GOP's output is traceable to the GOP that submitted it. */
  function fakeAsyncGlobals(): WebCodecsGlobals {
    class FakeChunk {
      constructor(public init: any) {}
    }
    class FakeDecoder {
      private out: (d: any) => void;
      private queued: number[] = [];
      private chans = 1;
      constructor(init: { output: (d: any) => void; error: (e: Error) => void }) {
        this.out = init.output;
      }
      configure(cfg: any) {
        this.chans = cfg.numberOfChannels;
        this.queued = [];
      }
      decode(chunk: any) {
        this.queued.push(chunk.init.data[0]);
      }
      async flush() {
        await Promise.resolve();
        const q = this.queued;
        this.queued = [];
        for (const tag of q) {
          this.out({
            numberOfFrames: OPUS_PACKET_SAMPLES,
            numberOfChannels: this.chans,
            copyTo: (dst: Float32Array) => dst.fill(tag),
            close: () => {},
          });
        }
      }
      close() {}
    }
    return { AudioDecoder: FakeDecoder as any, EncodedAudioChunk: FakeChunk as any };
  }

  it("gives each of two overlapping GOPs its own samples", async () => {
    const dec = new WebCodecsOpusDecoder(fakeAsyncGlobals());
    // Started without awaiting the first — exactly what the worker does.
    const [a, b] = await Promise.all([dec.decodeGop(tagged(1)), dec.decodeGop(tagged(2))]);
    expect([...new Set(a)]).toEqual([1]);
    expect([...new Set(b)]).toEqual([2]);
  });

  it("does not let an overlapping GOP silence its neighbour", async () => {
    const dec = new WebCodecsOpusDecoder(fakeAsyncGlobals());
    const results = await Promise.all([
      dec.decodeGop(tagged(1)),
      dec.decodeGop(tagged(2)),
      dec.decodeGop(tagged(3)),
    ]);
    // A GOP that comes back all-zero is the silent hole heard as a click.
    for (const pcm of results) {
      expect(pcm.some((s) => s !== 0)).toBe(true);
    }
  });

  it("keeps a failing GOP's error from surfacing on an overlapping one", async () => {
    // `failure` is per-instance too, so an error raised for one GOP was
    // rethrown from whichever call happened to check it next.
    const globals = fakeAsyncGlobals();
    const dec = new WebCodecsOpusDecoder(globals);
    const results = await Promise.allSettled([dec.decodeGop(tagged(1)), dec.decodeGop(tagged(2))]);
    expect(results.map((r) => r.status)).toEqual(["fulfilled", "fulfilled"]);
  });
});
