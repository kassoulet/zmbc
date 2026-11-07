/**
 * AV1 video encode worker — one WebCodecs `VideoEncoder` per worker, fed whole
 * GOPs by the pool in `av1-encode.ts`.
 *
 * Every GOP starts on a keyframe, so a GOP encoded here never references a
 * frame that another worker's encoder holds. The parent sorts the returned
 * chunks by timestamp and muxes one stream.
 *
 * Protocol (postMessage):
 *   Parent → Worker: { type: "start", config, pixelFormat, quantizer, wasm? }
 *                    `wasm` encodes 10-bit 4:4:4 with the bundled rav1e module
 *                    instead of WebCodecs; only config.width/height are read
 *                    then.
 *   Parent → Worker: { type: "frame", rgba, timestampUs, durationUs, keyFrame,
 *                    gopIndex }                        — rgba's buffer is transferred.
 *   Parent → Worker: { type: "flush" }
 *   Worker → Parent: { type: "ready" }   — encoder created and configured; the
 *                    pool hands out no frame before every worker said this.
 *   Worker → Parent: { type: "chunk", data, timestampUs, keyframe, gop, seq }
 *                    ← data's buffer is transferred. `gop` and `seq` place
 *                    the chunk in the stream when workers run out of order.
 *   Worker → Parent: { type: "ack" }     — frame queued into the encoder
 *   Worker → Parent: { type: "done" }    — flush finished
 *   Worker → Parent: { type: "error", message }
 */
import { AV1_COLOR_SPACE, rgbaToI420, rgbaToI444, rgbaToI44410, type Av1PixelFormat } from "./av1-frame";

const VideoEncoderCtor = (globalThis as any).VideoEncoder;
const VideoFrameCtor = (globalThis as any).VideoFrame;

let encoder: any = null;
let width = 0;
let height = 0;
let quantizer = 95; // worst-quality ceiling; the start message always sets it.
let bitrateBps = 0; // mean rate target; 0 = constant quantizer.
let reservoirFrames = 0; // rate-control window, frames.
let pixelFormat: Av1PixelFormat = "I444";
let failed = false;
/** Serializes frames so a GOP reaches the encoder in order. */
let chain = Promise.resolve();
/** GOP that produced each queued frame; read back when the chunk comes out. */
const gopByTimestamp = new Map<number, number>();
/** Last decoded frame's GOP: fallback for a chunk the encoder re-times. */
let lastGop = 0;
/** Next emission index within each GOP. */
const nextSeq = new Map<number, number>();

function fail(error: unknown): void {
  failed = true;
  self.postMessage({
    type: "error",
    message: error instanceof Error ? error.message : String(error),
  });
}

// ── wasm rav1e path ─────────────────────────────────────────────────────
// One `Av1GopEncoder` per GOP, created at the GOP's keyframe and finished at
// the next one (or at flush), so each worker owns whole GOPs like the
// WebCodecs path does.
let wasmMod: any = null;
let gop: any = null;
let gopId = 0;
let gopMeta: number[] = [];
let gopSeq = 0;

function emitPackets(packets: any[]): void {
  for (const pkt of packets) {
    const data = new Uint8Array(pkt.data);
    self.postMessage(
      {
        type: "chunk",
        data,
        timestampUs: gopMeta[pkt.inputFrameno] ?? 0,
        keyframe: pkt.keyframe,
        gop: gopId,
        seq: gopSeq++,
      },
      { transfer: [data.buffer as ArrayBuffer] },
    );
  }
}

function finishGop(): void {
  if (!gop) return;
  emitPackets(gop.finish());
  gop.free();
  gop = null;
}

async function startWasm(msg: any): Promise<void> {
  width = msg.config.width;
  height = msg.config.height;
  quantizer = msg.quantizer;
  bitrateBps = msg.bitrateBps ?? 0;
  reservoirFrames = msg.reservoirFrames ?? 0;
  const mod = await import("zmbc-encoder-wasm");
  await mod.default();
  if (typeof mod.Av1GopEncoder !== "function") {
    throw new Error("the encoder wasm has no AV1 encoder");
  }
  wasmMod = mod;
  fpsNum = msg.fpsNum;
  fpsDen = msg.fpsDen;
  self.postMessage({ type: "ready" });
}

let fpsNum = 30;
let fpsDen = 1;

function encodeWasmFrame(msg: any): void {
  if (msg.config) {
    width = msg.config.width;
    height = msg.config.height;
  }
  if (msg.keyFrame || !gop) {
    finishGop();
    gopId = msg.gopIndex;
    gopMeta = [];
    gopSeq = 0;
    gop = new wasmMod.Av1GopEncoder(width, height, fpsNum, fpsDen, quantizer, bitrateBps, reservoirFrames);
  }
  const i444 = rgbaToI44410(msg.rgba as Uint8Array, width, height);
  const plane = width * height;
  gopMeta.push(msg.timestampUs);
  emitPackets(
    gop.push_i444(i444.subarray(0, plane), i444.subarray(plane, plane * 2), i444.subarray(plane * 2)),
  );
  self.postMessage({ type: "ack" });
}

function start(msg: any): void {
  if (msg.wasm) {
    startWasm(msg).catch(fail);
    return;
  }
  if (!VideoEncoderCtor || !VideoFrameCtor) {
    throw new Error("this browser has no WebCodecs AV1 encoder");
  }
  width = msg.config.width;
  height = msg.config.height;
  quantizer = msg.quantizer;
  pixelFormat = msg.pixelFormat ?? "I444";
  encoder = new VideoEncoderCtor({
    output: (chunk: any) => {
      const data = new Uint8Array(chunk.byteLength);
      chunk.copyTo(data);
      const timestampUs = Number(chunk.timestamp);
      const gop = gopByTimestamp.get(timestampUs) ?? lastGop;
      gopByTimestamp.delete(timestampUs);
      const seq = nextSeq.get(gop) ?? 0;
      nextSeq.set(gop, seq + 1);
      self.postMessage(
        {
          type: "chunk",
          data,
          timestampUs,
          keyframe: chunk.type === "key",
          gop,
          seq,
        },
        { transfer: [data.buffer as ArrayBuffer] },
      );
    },
    error: fail,
  });
  encoder.configure(msg.config);
  // The pool waits for this before handing out any GOP, so a worker whose
  // encoder cannot be configured costs a fallback, not a failed upload.
  self.postMessage({ type: "ready" });
}

async function encodeFrame(msg: any): Promise<void> {
  if (failed) return;
  // Mirror the single-threaded driver's queue bound: keep ~8 frames queued,
  // then let the encoder drain before adding more.
  while (encoder.encodeQueueSize > 8) {
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
  // A new video mode starts at a keyframe: reconfigure before the frame goes in.
  // The encoder's control queue is ordered, so frames already queued still use
  // the old config.
  if (msg.config && (msg.config.width !== width || msg.config.height !== height)) {
    encoder.configure(msg.config);
    width = msg.config.width;
    height = msg.config.height;
    pixelFormat = msg.pixelFormat ?? pixelFormat;
  }
  const rgba = msg.rgba as Uint8Array;
  const planes = pixelFormat === "I444"
    ? rgbaToI444(rgba, width, height)
    : rgbaToI420(rgba, width, height);
  const frame = new VideoFrameCtor(planes, {
    format: pixelFormat,
    codedWidth: width,
    codedHeight: height,
    timestamp: msg.timestampUs,
    duration: msg.durationUs,
    colorSpace: AV1_COLOR_SPACE,
  });
  gopByTimestamp.set(msg.timestampUs, msg.gopIndex);
  lastGop = msg.gopIndex;
  encoder.encode(frame, { keyFrame: msg.keyFrame, av1: { quantizer } });
  frame.close();
  self.postMessage({ type: "ack" });
}

self.onmessage = (event: MessageEvent) => {
  const msg = event.data;
  if (msg?.type === "start") {
    try {
      start(msg);
    } catch (e) {
      fail(e);
    }
    return;
  }
  if (!encoder && !wasmMod) {
    fail(new Error("AV1 encode worker used before start"));
    return;
  }
  if (msg.type === "frame") {
    chain = chain
      .then(() => (wasmMod ? encodeWasmFrame(msg) : encodeFrame(msg)))
      .catch(fail);
  } else if (msg.type === "flush") {
    chain = chain
      .then(async () => {
        if (wasmMod) finishGop();
        else await encoder.flush();
        self.postMessage({ type: "done" });
      })
      .catch(fail);
  }
};
