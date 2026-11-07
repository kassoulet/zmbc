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
 *     { id, type: "decodeGopAudioOnly",  blockBytes: ArrayBuffer, gopStartFrame } ← transferred
 *     { id, type: "resetState",          headerBytes: Uint8Array, indexEntries: FooterIndexEntry[] }
 *     { id, type: "openGopStream",       blockBytes: ArrayBuffer, gopStartFrame, skipAudio? } ← transferred
 *     { id, type: "nextFrameBatch",      maxFrames: number, recycled: ArrayBuffer[] } ← transferred
 *     { id, type: "closeGopStream" }
 *
 *   Worker → Main:
 *     { id, type: "initialized" }
 *     { id, type: "loaded",              header, bpp, frameCount, metadataJson, footerIndex }
 *     { id, type: "streamingLoaded" }
 *     { id, type: "frameDecoded",        pixels: Uint8Array, lastAudio, lastAudioPcm, lastAudioSampleRate, lastAudioChannels, lastAudioStartFrame, lastGopWidth, lastGopHeight }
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
// WebCodecs `AudioDecoder` is the ONLY Opus path: the wasm build's pure-Rust
// decoder ran below real-time (~0.76×, a 255-packet GOP costs ~6.7s to decode
// 5.1s of audio), so the wasm decoder always hands over raw packets and we
// decode them natively here. On a browser without `AudioDecoder` support the
// probe below stays negative and Opus GOPs play SILENT — there is no fallback
// anymore.
let opusDecoder: WebCodecsOpusDecoder | null = null;
let passthrough = false;

let probed = false;

/**
 * Probe once, then create the WebCodecs decoder.
 *
 * `probed` is separate from `passthrough` because a *negative* result must
 * stick: `resetState` builds a new decoder on every seek, and re-probing there
 * would put an await on the seek path forever on browsers that will never
 * support it.
 */
async function enablePassthrough(): Promise<void> {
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
}

/**
 * Read the decoder's audio, decoding raw Opus through `AudioDecoder`. Returns
 * bytes in the same planar-f32 shape the wasm decoder produced, so the
 * message contract is unchanged.
 *
 * A WebCodecs failure degrades this GOP to silence rather than failing the
 * block — the same policy the wasm path applied to a bad Opus table, and for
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
  if (!bytes) return { bytes: null, pcm: false, sampleRate: 0, channels: 0 };
  if (!dec.last_audio_raw_opus) {
    // Compressed FLAC blob — the player decodes it via decodeAudioData.
    return {
      bytes,
      pcm: false,
      sampleRate: dec.last_audio_sample_rate,
      channels: dec.last_audio_channels,
    };
  }
  if (!opusDecoder) {
    // Raw Opus packets but no WebCodecs `AudioDecoder` — there is no
    // fallback anymore, so this GOP plays SILENT rather than shipping
    // undecoded packets as if they were PCM.
    return { bytes: null, pcm: false, sampleRate: 0, channels: 0 };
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

/**
 * The header as a plain object.
 *
 * `stateful.header` is a wasm-bindgen class whose fields are prototype
 * getters, so structured clone (the `postMessage` below) copies *none* of
 * them: the main thread used to receive `{}` and lose playback timing
 * (`framerate_num`/`den` → `NaN:NaN`) along with the pixel format and
 * compression labels. Copying field by field is what makes the header
 * survive the thread boundary.
 */
function plainHeader(h: any): Record<string, unknown> {
  return {
    width: h.width,
    height: h.height,
    framerate_num: h.framerate_num,
    framerate_den: h.framerate_den,
    pixel_format: h.pixel_format,
    compression: h.compression,
    audio_codec: h.audio_codec,
    audio_channels: h.audio_channels,
    audio_sample_rate: h.audio_sample_rate,
    audio_bits_per_sample: h.audio_bits_per_sample,
    flags: h.flags,
    frame_count: h.frame_count,
    gop_count: h.gop_count,
    display_aspect_ratio: h.display_aspect_ratio,
  };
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
        // Free any previous decoder (avoids a WASM memory leak on reload).
        stateful?.free();
        stateful = null; // a throwing constructor must not leave a freed handle
        const buf = new Uint8Array(data.buffer);
        stateful = new wasm.ZmbcWasmDecoder(buf);
        await enablePassthrough();
        const footerIndex: FooterIndexEntry[] = stateful.footer_index ?? [];
        self.postMessage({
          id,
          type: "loaded",
          audioBackend: passthrough ? "webcodecs" : "unavailable",
          header: plainHeader(stateful.header),
          bpp: stateful.bpp,
          frameCount: stateful.frame_count,
          metadataJson: stateful.metadata_json,
          footerIndex,
        });
        break;
      }

      // ── Streaming load ──────────────────────────────────────────────
      case "loadStreaming": {
        // Free any previous decoder (avoids a WASM memory leak on reload).
        stateful?.free();
        stateful = null; // a throwing constructor must not leave a freed handle
        const hb = new Uint8Array(data.headerBytes);
        const entries = data.indexEntries as FooterIndexEntry[];
        stateful = wasm.ZmbcWasmDecoder.newStreaming(hb, entries);
        await enablePassthrough();
        // Report the audio backend for the F1 overlay: WebCodecs is the only
        // Opus path, so a browser without it gets silent Opus and the overlay
        // is where a user would look to find that out.
        self.postMessage({
          id,
          type: "streamingLoaded",
          audioBackend: passthrough ? "webcodecs" : "unavailable",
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

      // ── Audio-only pre-decode ───────────────────────────────────────
      //
      // Decodes a GOP's audio without touching its video or the decoder's
      // streaming state, so audio can be prefetched even when the decoded-pixel
      // ceiling has disabled the full pre-decode.
      case "decodeGopAudioOnly": {
        const blockBytes = new Uint8Array(data.blockBytes);
        const res = stateful.decode_gop_audio_only(blockBytes, data.gopStartFrame);
        let pcm: Uint8Array | null = res ? res.pcm : null;
        if (res?.rawOpus) {
          // Raw Opus packets: only decodable through WebCodecs, which is the
          // only Opus path. Without it the prefetch can't produce PCM, and
          // handing the raw packets to the timeline as if they were PCM would
          // be worse than no prefetch — skip the GOP (boundary plays it
          // silent).
          if (!opusDecoder) {
            pcm = null;
          } else if (pcm) {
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

      // ── Streaming GOP decode ────────────────────────────────────────
      //
      // Frames come out a batch at a time so a 467 MiB GOP never exists as
      // one buffer. `recycled` carries buffers the main thread has finished
      // with, refilled here instead of allocating ~128 MB/s of garbage.
      case "openGopStream": {
        const blockBytes = new Uint8Array(data.blockBytes);
        const info = stateful.open_gop_stream(blockBytes, data.gopStartFrame, data.skipAudio === true);
        // `skipAudio` is set when the main thread's audio-only prefetch
        // (decodeGopAudioOnly) already delivered this GOP's PCM
        // to the timeline. Decoding it again here — a whole-GOP AudioDecoder
        // pass — would delay `gopStreamOpened`, and with it the first video
        // batch of the new GOP, by the same 27-120 ms the prefetch exists to
        // hide. The boundary's `_notifyAudioReady` no-ops on a null payload,
        // so skipping is safe: the audio is already scheduled.
        const audio = data.skipAudio ? null : await readAudio(stateful);
        const transfers: Transferable[] = [];
        if (audio?.bytes) transfers.push(audio.bytes.buffer);
        self.postMessage(
          {
            id,
            type: "gopStreamOpened",
            frameCount: info.frame_count,
            gopWidth: info.gop_width,
            gopHeight: info.gop_height,
            lastAudio: audio?.bytes ?? null,
            lastAudioPcm: audio?.pcm ?? false,
            lastAudioSampleRate: audio?.sampleRate ?? 0,
            lastAudioChannels: audio?.channels ?? 0,
            // When audio was skipped the wasm sidecar is stale from the
            // previous GOP — report the block's own start frame instead.
            lastAudioStartFrame: audio
              ? stateful.last_audio_start_frame
              : data.gopStartFrame,
          } as any,
          transfers as any,
        );
        break;
      }

      // Best-effort pre-decompress of the next GOP (see Decoder
      // `_maybePrepareNextGop`); `openGopStream` picks the body up.
      case "prepareGopStream": {
        stateful.prepare_gop_stream(new Uint8Array(data.blockBytes), data.gopStartFrame);
        self.postMessage({ id, type: "gopStreamPrepared" });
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
        // Free the previous decoder's WASM memory before replacing it.
        stateful?.free();
        stateful = null; // a throwing constructor must not leave a freed handle
        const hb = new Uint8Array(data.headerBytes);
        const entries = data.indexEntries as FooterIndexEntry[];
        stateful = wasm.ZmbcWasmDecoder.newStreaming(hb, entries);
        await enablePassthrough();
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
