/**
 * Opus GOP decoding via the browser's WebCodecs `AudioDecoder`.
 *
 * ## Why
 *
 * The wasm decoder used to carry a pure-Rust Opus implementation
 * (`vendor/opus-decoder`); it was removed after browser telemetry
 * measured it at **~26 ms per 20 ms packet**: a 255-packet GOP spends ~6.7 s
 * decoding 5.1 s of audio, i.e. 0.76× real-time. Below real-time cannot be
 * hidden by *any* scheduling — decode-ahead, a larger lookahead, incremental
 * frame delivery each still need 6.7 s of CPU per 5.1 s of playback. The
 * deficit only moves.
 *
 * `AudioDecoder` is now the **only** Opus path: it hands the packets to the
 * browser's native Opus decoder.
 *
 * ## This is not the path that was removed
 *
 * Commit `01572ba` deleted a per-GOP **Ogg** muxing path that fed
 * `decodeAudioData` — `ensureOggOpusTags`, page assembly, CRC helpers — because
 * storing raw Opus packets per GOP made it dead weight. `AudioDecoder` is a
 * different API that consumes **raw Opus packets**, which is exactly what the
 * per-GOP Opus packet table stores. None of the deleted Ogg machinery is
 * needed or reintroduced here; the only header involved is the
 * 19-byte `OpusHead` in {@link opusHeadDescription}, which has no pages and no
 * checksums.
 *
 * ## Trim semantics
 *
 * The `OpusHead` we synthesise declares **`pre_skip = 0`** and the encoder
 * lookahead is dropped here instead, by {@link fitPlanar}. That keeps the trim
 * and pad arithmetic in one place and bit-identical to the desktop decoder
 * (`zmbc_core::opus`), rather than splitting it across two implementations
 * that could disagree about a boundary sample. It also avoids depending on
 * how each browser applies container-declared pre-skip.
 *
 * Output is **planar** little-endian f32 — channel 0 in full, then channel 1 —
 * the layout the player's `AudioBuffer.copyToChannel` consumes directly.
 */

/** Samples per channel in every stored Opus packet: 20 ms at 48 kHz. */
export const OPUS_PACKET_SAMPLES = 960;

/** A GOP's undecoded Opus audio, as handed over by the wasm decoder. */
export interface RawOpusGop {
  /** The GOP's raw Opus packets, concatenated. */
  payload: Uint8Array;
  /** `packet_lens[]` — byte length of each packet, in order. */
  packetLens: Uint16Array | readonly number[];
  /** Encoder lookahead, dropped **once** from the head of the stream. */
  preSkip: number;
  /** Samples per channel this GOP owes its timeline slot (from the rational-framerate audio sample math). */
  spanSamples: number;
  channels: number;
  sampleRate: number;
}

/**
 * Split the concatenated payload into packets using the Opus packet length table.
 *
 * A table that overruns the payload is a corrupt file, not a recoverable
 * condition: decoding the truncated remainder would emit plausible-sounding
 * audio for a GOP whose framing we no longer understand.
 */
export function splitOpusPackets(
  payload: Uint8Array,
  packetLens: Uint16Array | readonly number[],
): Uint8Array[] {
  const out: Uint8Array[] = [];
  let at = 0;
  for (let i = 0; i < packetLens.length; i++) {
    const len = packetLens[i];
    if (at + len > payload.length) {
      throw new RangeError(
        `Opus packet ${i} runs past the payload (${at}+${len} > ${payload.length})`,
      );
    }
    out.push(payload.subarray(at, at + len));
    at += len;
  }
  return out;
}

/**
 * The 19-byte `OpusHead` identification header, as an `AudioDecoder`
 * `description`.
 *
 * `pre_skip` is deliberately 0 — see the module docs: the lookahead is dropped
 * by {@link fitPlanar} so one implementation owns the trim.
 */
export function opusHeadDescription(
  channels: number,
  inputSampleRate: number,
): Uint8Array {
  const buf = new Uint8Array(19);
  const view = new DataView(buf.buffer);
  buf.set([0x4f, 0x70, 0x75, 0x73, 0x48, 0x65, 0x61, 0x64], 0); // "OpusHead"
  buf[8] = 1; // version
  buf[9] = channels;
  view.setUint16(10, 0, true); // pre-skip — intentionally 0
  view.setUint32(12, inputSampleRate, true);
  view.setInt16(16, 0, true); // output gain
  buf[18] = 0; // channel mapping family: mono/stereo
  return buf;
}

/**
 * Assemble the planar result from per-channel decoded chunks.
 *
 * Mirrors the desktop decoder (`zmbc_core::opus`): drop `preSkip` frames once
 * from the head, then make the GOP's timeline slot authoritative — truncate a
 * long stream, leave a short one padded with silence (the output starts
 * zero-filled).
 *
 * `chunks[c]` is channel `c`'s decoded frames in order.
 */
export function fitPlanar(
  channels: number,
  preSkip: number,
  spanSamples: number,
  chunks: readonly (readonly Float32Array[])[],
): Float32Array {
  const out = new Float32Array(spanSamples * channels);
  for (let c = 0; c < channels; c++) {
    let dst = c * spanSamples;
    let remaining = spanSamples;
    let skip = preSkip;
    for (const chunk of chunks[c] ?? []) {
      if (remaining === 0) break;
      let off = 0;
      if (skip > 0) {
        off = Math.min(skip, chunk.length);
        skip -= off;
      }
      const take = Math.min(chunk.length - off, remaining);
      if (take > 0) {
        out.set(chunk.subarray(off, off + take), dst);
        dst += take;
        remaining -= take;
      }
    }
  }
  return out;
}

/** One in-flight {@link WebCodecsOpusDecoder.decodeGop}: where that call's
 *  `output` callbacks accumulate, and the first error raised against it. */
interface DecodeCall {
  /** `chunks[c]` is channel `c`'s decoded frames, in order. */
  chunks: Float32Array[][];
  failure: Error | null;
}

/** The slice of `AudioDecoder` this module needs, so tests can substitute it. */
export interface AudioDecoderLike {
  configure(config: unknown): void;
  decode(chunk: unknown): void;
  flush(): Promise<void>;
  close(): void;
}

/** Constructors pulled from the global scope, injectable for tests. */
export interface WebCodecsGlobals {
  AudioDecoder: {
    new (init: { output: (d: any) => void; error: (e: Error) => void }): AudioDecoderLike;
    isConfigSupported?: (c: unknown) => Promise<{ supported?: boolean }>;
  };
  EncodedAudioChunk: new (init: {
    type: string;
    timestamp: number;
    duration: number;
    data: Uint8Array;
  }) => unknown;
}

function globalWebCodecs(): WebCodecsGlobals | null {
  const g = globalThis as any;
  if (typeof g.AudioDecoder !== "function") return null;
  if (typeof g.EncodedAudioChunk !== "function") return null;
  return { AudioDecoder: g.AudioDecoder, EncodedAudioChunk: g.EncodedAudioChunk };
}

/**
 * Whether this browser can decode Opus through `AudioDecoder`.
 *
 * Returns false rather than throwing on any absence or rejection, so the caller
 * simply keeps the wasm decoder.
 */
export async function webCodecsOpusSupported(
  channels = 2,
  sampleRate = 48000,
  globals: WebCodecsGlobals | null = globalWebCodecs(),
): Promise<boolean> {
  if (!globals) return false;
  const probe = globals.AudioDecoder.isConfigSupported;
  if (typeof probe !== "function") return false;
  try {
    const probePromise = probe.call(globals.AudioDecoder, {
      codec: "opus",
      sampleRate,
      numberOfChannels: channels,
      description: opusHeadDescription(channels, sampleRate),
    });
    const timeoutPromise = new Promise<{ supported?: boolean }>((resolve) =>
      setTimeout(() => resolve({ supported: false }), 2000),
    );
    const res = await Promise.race([probePromise, timeoutPromise]);
    return res?.supported === true;
  } catch {
    return false;
  }
}

/**
 * Decodes whole GOPs of raw Opus through one `AudioDecoder`.
 *
 * Each GOP is an independent Opus stream with its own lookahead, so the decoder
 * is reconfigured per GOP rather than carried across a boundary — otherwise the
 * tail of one GOP would bleed into the head of the next.
 *
 * ## Overlapping calls
 *
 * Callers do **not** await one GOP before starting the next. The decode worker's
 * message handler stopped being atomic the moment audio decoding became async:
 * `openGopStream` suspends inside its audio read, and the audio-only prefetch
 * (`decodeGopAudioOnly`, which now runs at every boundary — the deleted
 * decode-ahead pixel ceiling that used to gate it) starts decoding on this same
 * instance while it is suspended.
 *
 * `AudioDecoder` is one stateful object that cannot decode two streams at once,
 * so {@link decodeGop} serialises: each call runs to completion before the next
 * begins, and each owns the collector its `output` callbacks write into. Without
 * both, a second call reconfigured the decoder and swapped the collector out
 * from under the first — one GOP returned its neighbour's samples and the other
 * returned silence, heard as a click at every boundary and noise while seeking.
 */
export class WebCodecsOpusDecoder {
  private readonly dec: AudioDecoderLike;
  private readonly globals: WebCodecsGlobals;
  /** The in-flight call's collector, or null between calls. See the class doc:
   *  bound to one `decodeGop` so a late `output` cannot land in another's. */
  private active: DecodeCall | null = null;
  /** Tail of the serialisation chain — the last scheduled call. */
  private queue: Promise<unknown> = Promise.resolve();

  constructor(globals: WebCodecsGlobals | null = globalWebCodecs()) {
    if (!globals) {
      throw new Error("WebCodecs AudioDecoder is unavailable in this scope");
    }
    this.globals = globals;
    this.dec = new globals.AudioDecoder({
      output: (data: any) => this.collect(data),
      // Errors surface asynchronously; hold the first and rethrow from
      // `decodeGop` so the caller can fall back for this GOP.
      error: (e: Error) => {
        if (this.active) this.active.failure ??= e;
      },
    });
  }

  private collect(data: any): void {
    try {
      const call = this.active;
      if (!call) return; // stray output after a call settled — not ours to keep
      const frames: number = data.numberOfFrames;
      const chans: number = data.numberOfChannels;
      for (let c = 0; c < chans && c < call.chunks.length; c++) {
        const buf = new Float32Array(frames);
        // `f32-planar` is requested explicitly: WebCodecs converts from
        // whatever the platform decoder produced, so the layout does not
        // vary by browser.
        data.copyTo(buf, { planeIndex: c, format: "f32-planar" });
        call.chunks[c].push(buf);
      }
    } finally {
      data.close?.();
    }
  }

  /**
   * Decode one GOP to planar f32. Rejects if the browser decoder errored.
   *
   * Safe to call without awaiting the previous GOP: calls queue and run one at
   * a time. A rejected GOP does not wedge the queue.
   */
  decodeGop(gop: RawOpusGop): Promise<Float32Array> {
    const run = this.queue.then(
      () => this.decodeGopExclusive(gop),
      () => this.decodeGopExclusive(gop),
    );
    this.queue = run.catch(() => {});
    return run;
  }

  /** One GOP, with exclusive use of the decoder. Never call directly. */
  private async decodeGopExclusive(gop: RawOpusGop): Promise<Float32Array> {
    // Per-GOP channels come from the file; Opus here is mono/stereo only,
    // and a bigger count would multiply every planar allocation below.
    if (!(gop.channels >= 1 && gop.channels <= 2)) {
      throw new Error(`Opus GOP declares ${gop.channels} channels (max 2)`);
    }
    const packets = splitOpusPackets(gop.payload, gop.packetLens);
    const call: DecodeCall = {
      chunks: Array.from({ length: gop.channels }, () => []),
      failure: null,
    };
    this.active = call;

    const perPacketUs = Math.round((OPUS_PACKET_SAMPLES * 1e6) / gop.sampleRate);
    let timestamp = 0;
    try {
      this.dec.configure({
        codec: "opus",
        sampleRate: gop.sampleRate,
        numberOfChannels: gop.channels,
        description: opusHeadDescription(gop.channels, gop.sampleRate),
      });

      for (const data of packets) {
        // Every Opus packet is independently decodable, so all are "key".
        this.dec.decode(
          new this.globals.EncodedAudioChunk({
            type: "key",
            timestamp,
            duration: perPacketUs,
            data,
          }),
        );
        timestamp += perPacketUs;
      }
      await this.dec.flush();
      if (call.failure) throw call.failure;
      return fitPlanar(gop.channels, gop.preSkip, gop.spanSamples, call.chunks);
    } finally {
      // Anything the decoder emits from here on belongs to no call.
      if (this.active === call) this.active = null;
    }
  }

  close(): void {
    try {
      this.dec.close();
    } catch {
      /* already closed */
    }
  }
}
