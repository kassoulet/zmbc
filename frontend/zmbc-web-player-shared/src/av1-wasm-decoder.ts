/**
 * Software AV1 decoder (dav1d compiled to wasm) for browsers whose WebCodecs
 * `VideoDecoder` rejects 4:4:4 (Firefox). 4:4:4 at 8, 10 or 12 bits: the
 * platform's AV1 renditions are 10-bit 4:4:4, older ones are 8-bit. Build the
 * module with `wasm-dav1d/build-dav1d-wasm.sh`.
 *
 * Two layers:
 *  - `Av1WasmDecoder` runs wherever it is instantiated (normally inside the
 *    worker) and returns zero-copy views over the wasm heap.
 *  - `Av1WasmDecoderClient` owns that worker and gives a promise API. Views
 *    cannot cross a worker boundary without SharedArrayBuffer, so the client's
 *    frames are RGBA, converted in the worker and transferred, not cloned.
 */
import createDav1d, { type Dav1dModule } from "./dav1d/dav1d.js";

/**
 * One decoded 4:4:4 picture. `stride` is samples per row (U and V share
 * `strideUv`); a 10/12-bit frame's planes are `Uint16Array`.
 */
export interface DecodedFrame {
  width: number;
  height: number;
  stride: number;
  strideUv: number;
  /** 8, 10 or 12. */
  bitDepth: number;
  planeY: Uint8Array | Uint16Array;
  planeU: Uint8Array | Uint16Array;
  planeV: Uint8Array | Uint16Array;
  /** The timestamp passed to `decode`. */
  timestamp: number;
}

/** What crosses the worker boundary: one transferable RGBA picture. */
export interface RgbaFrame {
  width: number;
  height: number;
  rgba: Uint8Array;
  timestamp: number;
}

const clamp = (v: number) => (v < 0 ? 0 : v > 255 ? 255 : v);

/**
 * I444 → RGBA, BT.709 full range: the inverse of the upload page's
 * `rgbaToI44410` and the colour tag the encoder writes. Handles 8-bit planes
 * and 10/12-bit `Uint16Array` planes; wide samples are reduced to 8 bits first
 * (the source was 8-bit, so the low bits are the precision the codec kept).
 */
export function i444ToRgba(frame: DecodedFrame, out: Uint8Array): void {
  const { width, height, stride, strideUv, planeY, planeU, planeV, bitDepth } = frame;
  const shift = Math.max(0, bitDepth - 8);
  const sample = (plane: Uint8Array | Uint16Array, index: number): number =>
    bitDepth > 8 ? (plane as Uint16Array)[index] >> shift : (plane as Uint8Array)[index];
  let o = 0;
  for (let y = 0; y < height; y++) {
    let iy = y * stride;
    let iuv = y * strideUv;
    for (let x = 0; x < width; x++, iy++, iuv++) {
      const luma = sample(planeY, iy);
      const u = sample(planeU, iuv) - 128;
      const v = sample(planeV, iuv) - 128;
      out[o++] = clamp(luma + ((403 * v + 128) >> 8));
      out[o++] = clamp(luma - ((48 * u + 120 * v + 128) >> 8));
      out[o++] = clamp(luma + ((475 * u + 128) >> 8));
      out[o++] = 255;
    }
  }
}

const FRAME_READY = 1;
const ERR_UNSUPPORTED = -1000;

export class Av1WasmDecoder {
  private mod: Dav1dModule | null = null;

  /** Load and instantiate the wasm module. `threads` is honored only by a pthreads build. */
  async init(threads = 1): Promise<void> {
    if (this.mod) return;
    const mod = await createDav1d({
      locateFile: (path) => new URL(`./dav1d/${path}`, import.meta.url).href,
    });
    const r = mod._init_decoder(threads);
    if (r !== 0) throw new Error(`dav1d init failed (${r})`);
    this.mod = mod;
  }

  /**
   * Decode one AV1 temporal unit; `null` while the decoder needs more data.
   *
   * The returned planes are views into the wasm heap, valid until the next
   * `decode`, `flush` or `destroy`: copy them (or upload to a texture) first.
   */
  decode(chunk: Uint8Array, timestamp: number): DecodedFrame | null {
    const mod = this.require();
    const buf = mod._input_buffer(chunk.length);
    if (!buf) throw new Error("dav1d: out of memory");
    mod.HEAPU8.set(chunk, buf); // after _input_buffer: the heap may have grown
    const sent = mod._decode_packet(buf, chunk.length, timestamp);
    if (sent !== 0) throw new Error(`dav1d decode failed (${sent})`);
    const got = mod._get_frame();
    if (got === 0) return null;
    if (got === ERR_UNSUPPORTED) throw new Error("dav1d: stream is not 4:4:4 at 8, 10 or 12 bits");
    if (got !== FRAME_READY) throw new Error(`dav1d get_frame failed (${got})`);

    // FrameInfo: 9 u32 words, then an f64 at byte 40 (see decoder_bridge.c).
    const at = mod._frame_info();
    const u32 = mod.HEAPU32.subarray(at >> 2, (at >> 2) + 9);
    const [width, height, strideBytes, strideUvBytes, ptrY, ptrU, ptrV, , bpc] = u32;
    const heap = mod.HEAPU8.buffer;
    // dav1d reports strides in bytes; `DecodedFrame` counts samples so both
    // the 8-bit and wide cases index the same way.
    const bytes = bpc > 8 ? 2 : 1;
    const stride = strideBytes / bytes;
    const strideUv = strideUvBytes / bytes;
    const view = (ptr: number, strideSamples: number) =>
      bpc > 8
        ? new Uint16Array(heap, ptr, strideSamples * height)
        : new Uint8Array(heap, ptr, strideSamples * height);
    return {
      width,
      height,
      stride,
      strideUv,
      bitDepth: bpc,
      planeY: view(ptrY, stride),
      planeU: view(ptrU, strideUv),
      planeV: view(ptrV, strideUv),
      timestamp: mod.HEAPF64[(at + 40) >> 3],
    };
  }

  /** Drop buffered state; the next chunk must be a keyframe (use after a seek). */
  flush(): void {
    this.mod?._flush_decoder();
  }

  destroy(): void {
    this.mod?._destroy_decoder();
    this.mod = null;
  }

  private require(): Dav1dModule {
    if (!this.mod) throw new Error("Av1WasmDecoder used before init()");
    return this.mod;
  }
}

// ── Worker side ────────────────────────────────────────────────────────────

type Distribute<T> = T extends unknown ? Omit<T, "id"> : never;
type Request =
  | { id: number; op: "init"; threads: number }
  | { id: number; op: "decode"; chunk: Uint8Array; timestamp: number }
  | { id: number; op: "flush" };

/** Wire the decoder to `postMessage`; the worker entry point calls this once. */
export function serveAv1WasmDecoder(scope: {
  onmessage: ((e: MessageEvent<Request>) => void) | null;
  postMessage(message: unknown, transfer?: Transferable[]): void;
}): void {
  const decoder = new Av1WasmDecoder();
  scope.onmessage = async ({ data }) => {
    try {
      if (data.op === "init") {
        await decoder.init(data.threads);
        scope.postMessage({ id: data.id, ok: true, frame: null });
      } else if (data.op === "flush") {
        decoder.flush();
        scope.postMessage({ id: data.id, ok: true, frame: null });
      } else {
        const f = decoder.decode(data.chunk, data.timestamp);
        if (!f) {
          scope.postMessage({ id: data.id, ok: true, frame: null });
          return;
        }
        // Converted here, straight from the wasm heap: the main thread only
        // ever sees one RGBA buffer, and no plane copies are made.
        const frame: RgbaFrame = {
          width: f.width,
          height: f.height,
          rgba: new Uint8Array(f.width * f.height * 4),
          timestamp: f.timestamp,
        };
        i444ToRgba(f, frame.rgba);
        scope.postMessage({ id: data.id, ok: true, frame }, [frame.rgba.buffer]);
      }
    } catch (e) {
      scope.postMessage({ id: data.id, ok: false, error: e instanceof Error ? e.message : String(e) });
    }
  };
}

// ── Main-thread client ─────────────────────────────────────────────────────

/** Promise API over a dedicated decode worker. Requests are answered in order. */
export class Av1WasmDecoderClient {
  private worker: Worker | null = null;
  private nextId = 0;
  private pending = new Map<number, { resolve: (f: RgbaFrame | null) => void; reject: (e: Error) => void }>();

  async init(threads = 1): Promise<void> {
    if (!this.worker) {
      this.worker = new Worker(new URL("./av1-wasm-decoder.worker.ts", import.meta.url), { type: "module" });
      this.worker.onmessage = ({ data }) => {
        const p = this.pending.get(data.id);
        this.pending.delete(data.id);
        if (data.ok) p?.resolve(data.frame);
        else p?.reject(new Error(data.error));
      };
      this.worker.onerror = (e) => this.failAll(new Error(e.message || "AV1 wasm decoder worker failed"));
    }
    await this.call({ op: "init", threads });
  }

  /** `chunk`'s buffer is transferred to the worker. */
  decode(chunk: Uint8Array, timestamp: number): Promise<RgbaFrame | null> {
    return this.call({ op: "decode", chunk, timestamp }, [chunk.buffer as ArrayBuffer]);
  }

  async flush(): Promise<void> {
    await this.call({ op: "flush" });
  }

  destroy(): void {
    this.worker?.terminate();
    this.worker = null;
    this.failAll(new Error("decoder destroyed"));
  }

  private call(
    req: Distribute<Request>,
    transfer: Transferable[] = [],
  ): Promise<RgbaFrame | null> {
    const worker = this.worker;
    if (!worker) return Promise.reject(new Error("Av1WasmDecoderClient used before init()"));
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      worker.postMessage({ ...req, id }, transfer);
    });
  }

  private failAll(error: Error): void {
    for (const p of this.pending.values()) p.reject(error);
    this.pending.clear();
  }
}
