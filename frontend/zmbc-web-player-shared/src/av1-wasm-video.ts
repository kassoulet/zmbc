/**
 * A `VideoDecoder` look-alike backed by dav1d (wasm), for the browsers whose
 * WebCodecs rejects AV1 4:4:4 (Firefox). `Av1MkvPlayer` swaps it in for the
 * native decoder when `isConfigSupported` says no; nothing else in the engine
 * changes, because it speaks the same `Av1WebCodecs` surface.
 *
 * Decoding runs in a worker (`Av1WasmDecoderClient`), so `decode()` returns at
 * once and frames arrive through `output`, in order, exactly as WebCodecs does.
 *
 * Imported lazily (`loadAv1WasmVideo`): Chromium and every browser that can
 * decode natively never download the ~550 KB wasm.
 */
import { Av1WasmDecoderClient, i444ToRgba, type RgbaFrame } from "./av1-wasm-decoder";
import type { Av1VideoDecoderLike, Av1VideoFrameLike, Av1WebCodecs } from "./av1-mkv-player";

export { i444ToRgba };

class WasmVideoFrame implements Av1VideoFrameLike {
  readonly timestamp: number;
  readonly displayWidth: number;
  readonly displayHeight: number;

  constructor(private frame: RgbaFrame) {
    this.timestamp = frame.timestamp;
    this.displayWidth = frame.width;
    this.displayHeight = frame.height;
  }

  copyTo(destination: Uint8Array, options?: unknown): void {
    const format = (options as { format?: string } | undefined)?.format;
    if (format && format !== "RGBA") throw new Error(`wasm AV1 frame cannot convert to ${format}`);
    destination.set(this.frame.rgba);
  }

  close(): void {}
}

class WasmChunk {
  readonly type: "key" | "delta";
  readonly timestamp: number;
  readonly data: Uint8Array;

  constructor(init: { type: "key" | "delta"; timestamp: number; data: Uint8Array }) {
    this.type = init.type;
    this.timestamp = init.timestamp;
    this.data = init.data;
  }
}

/** dav1d instances (workers) a stream is spread over: whole GOPs per worker, so
 *  no instance ever needs another's reference frames. Two cores stay free for
 *  the page and the audio; four is plenty for the 640×480-class captures. */
const MAX_DECODERS = 4;

function decoderCount(): number {
  const cores = (globalThis as { navigator?: { hardwareConcurrency?: number } }).navigator?.hardwareConcurrency ?? 2;
  return Math.max(1, Math.min(MAX_DECODERS, Math.floor(cores) - 2));
}

class WasmVideoDecoder implements Av1VideoDecoderLike {
  private readonly clients = Array.from({ length: decoderCount() }, () => new Av1WasmDecoderClient());
  /** Worker taking the current GOP; advances at every keyframe. */
  private current = -1;
  private ready: Promise<void> | null = null;
  /** Serializes delivery so frames come out in decode order. */
  private chain: Promise<void> = Promise.resolve();
  /** Bumped by reset/close: results of older work are dropped, as after a WebCodecs `reset()`. */
  private epoch = 0;

  constructor(
    private readonly init: { output: (frame: Av1VideoFrameLike) => void; error: (error: Error) => void },
  ) {}

  configure(): void {
    this.ready ??= Promise.all(this.clients.map((c) => c.init())).then(
      () => undefined,
      (e) => {
        this.init.error(e instanceof Error ? e : new Error(String(e)));
        throw e;
      },
    );
  }

  decode(chunk: unknown): void {
    const { type, timestamp, data } = chunk as WasmChunk;
    // A keyframe opens a GOP: hand it to the next worker, and its deltas follow.
    if (type === "key" || this.current < 0) this.current = (this.current + 1) % this.clients.length;
    const client = this.clients[this.current];
    const epoch = this.epoch;
    // The worker takes ownership of the buffer; `data` is a view into the
    // whole cluster, so hand over a copy.
    const bytes = data.slice();
    // Posted to the worker at once (it answers FIFO), so the next packet is
    // decoding while this frame's result is still crossing back, and other
    // GOPs decode on their own workers meanwhile.
    const result = this.ready!.then(() =>
      epoch === this.epoch ? client.decode(bytes, timestamp) : null,
    );
    // Only delivery is serialized, so frames still come out in decode order.
    this.chain = this.chain.then(async () => {
      try {
        const frame = await result;
        if (frame && epoch === this.epoch) this.init.output(new WasmVideoFrame(frame));
      } catch (e) {
        if (epoch === this.epoch) this.init.error(e instanceof Error ? e : new Error(String(e)));
      }
    });
  }

  flush(): Promise<void> {
    return this.chain;
  }

  reset(): void {
    this.epoch++;
    this.current = -1;
    // Posted now, behind the decodes already sent and ahead of the next ones:
    // each dav1d is flushed after the old timeline and before the new keyframe.
    const flushed = this.ready!
      .then(() => Promise.all(this.clients.map((c) => c.flush())))
      .then(() => undefined, () => undefined);
    this.chain = this.chain.then(() => flushed);
  }

  close(): void {
    this.epoch++;
    for (const c of this.clients) c.destroy();
  }
}

/** The wasm decoder as an `Av1WebCodecs`, for `Av1PlayerEnv.wasmVideo`. */
export async function loadAv1WasmVideo(): Promise<Av1WebCodecs> {
  return {
    VideoDecoder: WasmVideoDecoder as unknown as Av1WebCodecs["VideoDecoder"],
    EncodedVideoChunk: WasmChunk as unknown as Av1WebCodecs["EncodedVideoChunk"],
  };
}
