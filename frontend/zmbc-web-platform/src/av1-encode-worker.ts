/**
 * AV1 video encode worker — one WebCodecs `VideoEncoder` per worker, fed whole
 * GOPs by the pool in `av1-encode.ts`.
 *
 * Every GOP starts on a keyframe, so a GOP encoded here never references a
 * frame that another worker's encoder holds. The parent sorts the returned
 * chunks by timestamp and muxes one stream.
 *
 * Protocol (postMessage):
 *   Parent → Worker: { type: "start", config, pixelFormat, quantizer }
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
import { rgbaToI420, rgbaToI444, type Av1PixelFormat } from "./av1-frame";

const VideoEncoderCtor = (globalThis as any).VideoEncoder;
const VideoFrameCtor = (globalThis as any).VideoFrame;

let encoder: any = null;
let width = 0;
let height = 0;
let quantizer = 8;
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

function start(msg: any): void {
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
  if (!encoder) {
    fail(new Error("AV1 encode worker used before start"));
    return;
  }
  if (msg.type === "frame") {
    chain = chain.then(() => encodeFrame(msg)).catch(fail);
  } else if (msg.type === "flush") {
    chain = chain
      .then(async () => {
        await encoder.flush();
        self.postMessage({ type: "done" });
      })
      .catch(fail);
  }
};
