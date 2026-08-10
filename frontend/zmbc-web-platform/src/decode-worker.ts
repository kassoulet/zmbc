/**
 * Decode worker — runs the WASM ZMBC decoder off the main thread.
 *
 * Protocol (request/response with `id` matching):
 *
 *   Main → Worker:
 *     { id, type: "initWasm",           module?: WebAssembly.Module }
 *     { id, type: "loadFromArrayBuffer", buffer: ArrayBuffer }       ← transferred
 *     { id, type: "loadStreaming",       headerBytes: Uint8Array, indexEntries: FooterIndexEntry[] }
 *     { id, type: "decodeFrame",         index: number }
 *     { id, type: "decodeFrameBlock",    blockBytes: ArrayBuffer }   ← transferred
 *     { id, type: "decodeGopAudioOnly",  blockBytes: ArrayBuffer, gopStartFrame } ← transferred
 *     { id, type: "resetState",          headerBytes: Uint8Array, indexEntries: FooterIndexEntry[] }
 *     { id, type: "openGopStream",       blockBytes: ArrayBuffer, gopStartFrame } ← transferred
 *     { id, type: "nextFrameBatch",      maxFrames: number, recycled: ArrayBuffer[] } ← transferred
 *     { id, type: "closeGopStream" }
 *
 *   Worker → Main:
 *     { id, type: "initialized" }
 *     { id, type: "loaded",              header, bpp, frameCount, metadataJson, footerIndex }
 *     { id, type: "streamingLoaded" }
 *     { id, type: "frameDecoded",        pixels: Uint8Array, lastAudio, lastAudioPcm, lastAudioSampleRate, lastAudioChannels, lastAudioStartFrame, lastGopWidth, lastGopHeight }
 *     { id, type: "blockDecoded",        allPixels: Uint8Array, lastAudio, lastAudioPcm, lastAudioSampleRate, lastAudioChannels, lastAudioStartFrame, lastGopWidth, lastGopHeight }
 *     { id, type: "gopAudioDecoded",    pcm, sampleRate, channels, startFrame }
 *     { id, type: "stateReset" }
 *     { id, type: "gopStreamOpened",     frameCount, gopWidth, gopHeight, lastAudio, lastAudioPcm, lastAudioSampleRate, lastAudioChannels, lastAudioStartFrame }
 *     { id, type: "frameBatch",          frames: Uint8Array[], done: boolean }
 *     { id, type: "gopStreamClosed" }
 *     { id, type: "error",              message }
 *
 * Transferables are used for large ArrayBuffers to avoid copies across
 * the thread boundary: blockBytes → worker, allPixels ← worker.
 *
 * ## Handlers must not interleave
 *
 * Everything below shares mutable state: the `stateful` wasm decoder, its
 * `last_*` sidecar registers, and the single `opusDecoder`. The main thread's
 * RPC keeps several requests in flight at once (`Decoder._callWorker` resolves
 * by `id`, not in order), so nothing upstream enforces one-at-a-time.
 *
 * That was safe only while every handler ran start to finish without yielding.
 * Decoding Opus through `AudioDecoder` made the audio read `await`, and a
 * suspended handler lets the next message run *inside* it — a `resetState` from
 * a seek replaced `stateful` while `decodeFrameBlock` was suspended, so the
 * `last_audio_start_frame` / `last_gop_*` read after the await came from the
 * fresh decoder and the GOP's audio was posted against the wrong slot.
 *
 * {@link enqueue} restores the invariant by chaining handlers, which is what
 * the synchronous wasm decode used to provide implicitly. The worker is
 * single-threaded regardless, so this costs no throughput.
 */

import {
  WebCodecsOpusDecoder,
  webCodecsOpusSupported,
} from "zmbc-web-player-shared/opus-webcodecs";

// ── Types (declared inline — no import from shared package needed for the
//    worker's separate Vite compilation context) ──────────────────────────

interface FooterIndexEntry {
  offset: number;
  is_keyframe: boolean;
  /** Per-GOP frame count (current 8-byte index entries only). Absent/0
   *  for legacy 4-byte entries. Passed through to the WASM decoder. */
  frame_count?: number;
}

// ── Worker state ───────────────────────────────────────────────────────

let wasm: any = null;
let stateful: any = null;

// ── Opus via WebCodecs ──────────────────────────────────────────────────
//
// The wasm build's pure-Rust Opus decoder runs at ~0.76x real-time (a
// 255-packet GOP costs ~6.7s to decode 5.1s of audio), which no amount of
// scheduling can hide. When the browser exposes `AudioDecoder` we ask the
// wasm decoder to hand over raw packets instead and decode them natively
// here; otherwise `passthrough` stays false and nothing changes.
let opusDecoder: WebCodecsOpusDecoder | null = null;
let passthrough = false;

let probed = false;

/**
 * Probe once, then apply to a freshly constructed decoder instance.
 *
 * `probed` is separate from `passthrough` because a *negative* result must
 * stick: `resetState` builds a new decoder on every seek, and re-probing there
 * would put an await on the seek path forever on browsers that will never
 * support it.
 */
async function enablePassthrough(dec: any): Promise<void> {
  if (!probed) {
    probed = true;
    if (await webCodecsOpusSupported()) {
      try {
        opusDecoder = new WebCodecsOpusDecoder();
        passthrough = true;
      } catch {
        passthrough = false;
      }
    }
  }
  if (passthrough) dec.set_opus_passthrough(true);
}

/**
 * Read the decoder's audio, decoding raw Opus through `AudioDecoder` when the
 * wasm side passed packets through. Returns bytes in the same planar-f32 shape
 * the wasm decoder produces, so the message contract is unchanged.
 *
 * A WebCodecs failure degrades this GOP to silence rather than failing the
 * block — the same policy the wasm path applies to a bad Opus table, and for
 * the same reason: the pixels decoded fine.
 */
async function readAudio(dec: any): Promise<{
  bytes: Uint8Array | null;
  pcm: boolean;
  sampleRate: number;
  channels: number;
}> {
  const raw: Uint8Array = dec.last_audio;
  const bytes = raw?.length > 0 ? raw.slice(0) : null;
  if (!bytes || !dec.last_audio_raw_opus || !opusDecoder) {
    return {
      bytes,
      pcm: dec.last_audio_pcm,
      sampleRate: dec.last_audio_sample_rate,
      channels: dec.last_audio_channels,
    };
  }
  const channels: number = dec.last_audio_channels;
  const sampleRate: number = dec.last_audio_sample_rate;
  try {
    const planar = await opusDecoder.decodeGop({
      payload: bytes,
      packetLens: dec.last_audio_packet_lens,
      preSkip: dec.last_audio_pre_skip,
      spanSamples: dec.last_audio_span_samples,
      channels,
      sampleRate,
    });
    return {
      bytes: new Uint8Array(planar.buffer, planar.byteOffset, planar.byteLength),
      pcm: true,
      sampleRate,
      channels,
    };
  } catch (err) {
    console.warn("[zm-worker] WebCodecs Opus decode failed, GOP plays SILENT —", err);
    return { bytes: null, pcm: false, sampleRate: 0, channels: 0 };
  }
}

// ── Message handler ────────────────────────────────────────────────────

/** Tail of the handler chain — see "Handlers must not interleave" above. */
let jobs: Promise<void> = Promise.resolve();

self.onmessage = (e: MessageEvent) => {
  // Runs on both settle paths so one failed job cannot wedge the queue.
  jobs = jobs.then(
    () => handleMessage(e),
    () => handleMessage(e),
  );
};

async function handleMessage(e: MessageEvent): Promise<void> {
  const { id, type, ...data } = e.data;

  try {
    switch (type) {
      // ── Init ────────────────────────────────────────────────────────
      case "initWasm": {
        const mod = await import("zmbc-decoder-wasm");
        if (data.module instanceof WebAssembly.Module) {
          mod.initSync({ module: data.module });
        } else {
          await mod.default();
        }
        wasm = mod;
        self.postMessage({ id, type: "initialized" });
        break;
      }

      // ── Full-file load ──────────────────────────────────────────────
      case "loadFromArrayBuffer": {
        const buf = new Uint8Array(data.buffer);
        stateful = new wasm.ZmbcWasmDecoder(buf);
        await enablePassthrough(stateful);
        const footerIndex: FooterIndexEntry[] = stateful.footer_index ?? [];
        self.postMessage({
          id,
          type: "loaded",
          audioBackend: passthrough ? "webcodecs" : "wasm",
          header: stateful.header,
          bpp: stateful.bpp,
          frameCount: stateful.frame_count,
          metadataJson: stateful.metadata_json,
          footerIndex,
        });
        break;
      }

      // ── Streaming load ──────────────────────────────────────────────
      case "loadStreaming": {
        const hb = new Uint8Array(data.headerBytes);
        const entries = data.indexEntries as FooterIndexEntry[];
        stateful = wasm.ZmbcWasmDecoder.newStreaming(hb, entries);
        await enablePassthrough(stateful);
        // Report which audio backend won the probe: on a browser without
        // WebCodecs the wasm fallback decodes Opus below real-time, and the
        // F1 overlay is where a user would look to find that out.
        self.postMessage({
          id,
          type: "streamingLoaded",
          audioBackend: passthrough ? "webcodecs" : "wasm",
        });
        break;
      }

      // ── Decode single frame (full-file mode) ────────────────────────
      case "decodeFrame": {
        const pixels: Uint8Array = stateful.decode_frame(data.index);
        // Must copy out of WASM linear memory — transferring the WASM
        // memory ArrayBuffer would destroy the instance.
        const copy = pixels.slice(0);
        const audio1 = await readAudio(stateful);
        const audioCopy = audio1.bytes;
        const transfers1: Transferable[] = [copy.buffer];
        if (audioCopy) transfers1.push(audioCopy.buffer);
        self.postMessage(
          {
            id,
            type: "frameDecoded",
            pixels: copy,
            lastAudio: audioCopy,
            lastAudioPcm: audio1.pcm,
            lastAudioSampleRate: audio1.sampleRate,
            lastAudioChannels: audio1.channels,
            lastAudioStartFrame: stateful.last_audio_start_frame,
            lastGopWidth: stateful.last_gop_width,
            lastGopHeight: stateful.last_gop_height,
          } as any,
          transfers1 as any,
        );
        break;
      }

      // ── Decode GOP block (streaming mode) ───────────────────────────
      case "decodeFrameBlock": {
        const blockBytes = new Uint8Array(data.blockBytes);
        // Split the decode cost: the wasm call vs. copying its output out of
        // the wasm heap. A whole-GOP decode is the single most expensive thing
        // the player does, and until these were measured separately there was
        // no way to tell a slow codec from a slow copy.
        const _t0 = performance.now();
        const allPixels: Uint8Array = stateful.decode_frame_block(blockBytes);
        const _tDecode = performance.now() - _t0;
        const _t1 = performance.now();
        const allCopy = allPixels.slice(0);
        const _tCopy = performance.now() - _t1;
        // eslint-disable-next-line no-console
        console.log(
          `[zm-worker] decodeFrameBlock: wasm ${_tDecode.toFixed(0)}ms, ` +
            `copy-out ${_tCopy.toFixed(0)}ms, ${(allCopy.length / 1048576).toFixed(1)} MiB ` +
            `(${stateful.last_gop_width}x${stateful.last_gop_height})`,
        );
        const _t2 = performance.now();
        const audio2 = await readAudio(stateful);
        const audioCopy = audio2.bytes;
        if (stateful.last_audio_raw_opus) {
          // eslint-disable-next-line no-console
          console.log(
            `[zm-worker] WebCodecs Opus: ${(performance.now() - _t2).toFixed(0)}ms`,
          );
        }
        const transfers2: Transferable[] = [allCopy.buffer];
        if (audioCopy) transfers2.push(audioCopy.buffer);
        self.postMessage(
          {
            id,
            type: "blockDecoded",
            allPixels: allCopy,
            lastAudio: audioCopy,
            lastAudioPcm: audio2.pcm,
            lastAudioSampleRate: audio2.sampleRate,
            lastAudioChannels: audio2.channels,
            lastAudioStartFrame: stateful.last_audio_start_frame,
            lastGopWidth: stateful.last_gop_width,
            lastGopHeight: stateful.last_gop_height,
          } as any,
          transfers2 as any,
        );
        break;
      }

      // ── Audio-only pre-decode (OPUS.md F6) ──────────────────────────
      //
      // Decodes a GOP's audio without touching its video or the decoder's
      // streaming state, so audio can be prefetched even when the decoded-pixel
      // ceiling has disabled the full pre-decode.
      case "decodeGopAudioOnly": {
        const blockBytes = new Uint8Array(data.blockBytes);
        const res = stateful.decode_gop_audio_only(blockBytes, data.gopStartFrame);
        let pcm: Uint8Array | null = res ? res.pcm : null;
        if (res?.rawOpus && opusDecoder && pcm) {
          try {
            const planar = await opusDecoder.decodeGop({
              payload: pcm,
              packetLens: res.packetLens,
              preSkip: res.preSkip,
              spanSamples: res.spanSamples,
              channels: res.channels,
              sampleRate: res.sampleRate,
            });
            pcm = new Uint8Array(planar.buffer, planar.byteOffset, planar.byteLength);
          } catch (err) {
            // Prefetch is an optimisation; a failure here must not break the
            // walk. The boundary will decode this GOP's audio itself.
            console.warn("[zm-worker] WebCodecs Opus prefetch failed —", err);
            pcm = null;
          }
        }
        const copy = pcm && pcm.length > 0 ? pcm.slice(0) : null;
        self.postMessage(
          {
            id,
            type: "gopAudioDecoded",
            pcm: copy,
            sampleRate: res ? res.sampleRate : 0,
            channels: res ? res.channels : 0,
            startFrame: data.gopStartFrame,
          } as any,
          (copy ? [copy.buffer] : []) as any,
        );
        break;
      }

      // ── Streaming GOP decode ────────────────────────────────
      //
      // Frames come out a batch at a time so a 467 MiB GOP never exists as
      // one buffer. `recycled` carries buffers the main thread has finished
      // with, refilled here instead of allocating ~128 MB/s of garbage.
      case "openGopStream": {
        const blockBytes = new Uint8Array(data.blockBytes);
        const info = stateful.open_gop_stream(blockBytes, data.gopStartFrame);
        const audio = await readAudio(stateful);
        const transfers: Transferable[] = [];
        if (audio.bytes) transfers.push(audio.bytes.buffer);
        self.postMessage(
          {
            id,
            type: "gopStreamOpened",
            frameCount: info.frame_count,
            gopWidth: info.gop_width,
            gopHeight: info.gop_height,
            lastAudio: audio.bytes,
            lastAudioPcm: audio.pcm,
            lastAudioSampleRate: audio.sampleRate,
            lastAudioChannels: audio.channels,
            lastAudioStartFrame: stateful.last_audio_start_frame,
          } as any,
          transfers as any,
        );
        break;
      }

      case "nextFrameBatch": {
        const view: Uint8Array = stateful.stream_next_batch(data.maxFrames);
        const produced: number = stateful.stream_batch_frame_count;
        const frameSize = produced > 0 ? view.length / produced : 0;
        const recycled: ArrayBuffer[] = data.recycled ?? [];
        const frames: Uint8Array[] = [];
        const transfers: Transferable[] = [];
        for (let i = 0; i < produced; i++) {
          // A recycled buffer is only reusable at the same frame size — a
          // multi-res file changes dimensions at a GOP boundary.
          const reuse = recycled.pop();
          const buf =
            reuse && reuse.byteLength === frameSize
              ? new Uint8Array(reuse)
              : new Uint8Array(frameSize);
          buf.set(view.subarray(i * frameSize, (i + 1) * frameSize));
          frames.push(buf);
          transfers.push(buf.buffer);
        }
        self.postMessage(
          {
            id,
            type: "frameBatch",
            frames,
            done: stateful.stream_frames_remaining === 0,
          } as any,
          transfers as any,
        );
        break;
      }

      case "closeGopStream": {
        stateful.close_gop_stream();
        self.postMessage({ id, type: "gopStreamClosed" });
        break;
      }

      // ── Reset streaming state (seek) ────────────────────────────────
      case "resetState": {
        const hb = new Uint8Array(data.headerBytes);
        const entries = data.indexEntries as FooterIndexEntry[];
        stateful = wasm.ZmbcWasmDecoder.newStreaming(hb, entries);
        await enablePassthrough(stateful);
        self.postMessage({ id, type: "stateReset" });
        break;
      }

      default:
        self.postMessage({ id, type: "error", message: `Unknown message type: ${type}` });
    }
  } catch (err: any) {
    self.postMessage({ id, type: "error", message: err.message ?? String(err) });
  }
}
