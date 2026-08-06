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
 *
 *   Worker → Main:
 *     { id, type: "initialized" }
 *     { id, type: "loaded",              header, bpp, frameCount, metadataJson, footerIndex }
 *     { id, type: "streamingLoaded" }
 *     { id, type: "frameDecoded",        pixels: Uint8Array, lastAudio, lastAudioPcm, lastAudioSampleRate, lastAudioChannels, lastAudioStartFrame, lastGopWidth, lastGopHeight }
 *     { id, type: "blockDecoded",        allPixels: Uint8Array, lastAudio, lastAudioPcm, lastAudioSampleRate, lastAudioChannels, lastAudioStartFrame, lastGopWidth, lastGopHeight }
 *     { id, type: "gopAudioDecoded",    pcm, sampleRate, channels, startFrame }
 *     { id, type: "stateReset" }
 *     { id, type: "error",              message }
 *
 * Transferables are used for large ArrayBuffers to avoid copies across
 * the thread boundary: blockBytes → worker, allPixels ← worker.
 */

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

// ── Message handler ────────────────────────────────────────────────────

self.onmessage = async (e: MessageEvent) => {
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
        const footerIndex: FooterIndexEntry[] = stateful.footer_index ?? [];
        self.postMessage({
          id,
          type: "loaded",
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
        self.postMessage({ id, type: "streamingLoaded" });
        break;
      }

      // ── Decode single frame (full-file mode) ────────────────────────
      case "decodeFrame": {
        const pixels: Uint8Array = stateful.decode_frame(data.index);
        // Must copy out of WASM linear memory — transferring the WASM
        // memory ArrayBuffer would destroy the instance.
        const copy = pixels.slice(0);
        const lastAudio: Uint8Array = stateful.last_audio;
        const audioCopy = lastAudio?.length > 0 ? lastAudio.slice(0) : null;
        const transfers1: Transferable[] = [copy.buffer];
        if (audioCopy) transfers1.push(audioCopy.buffer);
        self.postMessage(
          {
            id,
            type: "frameDecoded",
            pixels: copy,
            lastAudio: audioCopy,
            lastAudioPcm: stateful.last_audio_pcm,
            lastAudioSampleRate: stateful.last_audio_sample_rate,
            lastAudioChannels: stateful.last_audio_channels,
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
        const allPixels: Uint8Array = stateful.decode_frame_block(blockBytes);
        const allCopy = allPixels.slice(0);
        const lastAudio: Uint8Array = stateful.last_audio;
        const audioCopy = lastAudio?.length > 0 ? lastAudio.slice(0) : null;
        const transfers2: Transferable[] = [allCopy.buffer];
        if (audioCopy) transfers2.push(audioCopy.buffer);
        self.postMessage(
          {
            id,
            type: "blockDecoded",
            allPixels: allCopy,
            lastAudio: audioCopy,
            lastAudioPcm: stateful.last_audio_pcm,
            lastAudioSampleRate: stateful.last_audio_sample_rate,
            lastAudioChannels: stateful.last_audio_channels,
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
        const pcm: Uint8Array | null = res ? res.pcm : null;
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

      // ── Reset streaming state (seek) ────────────────────────────────
      case "resetState": {
        const hb = new Uint8Array(data.headerBytes);
        const entries = data.indexEntries as FooterIndexEntry[];
        stateful = wasm.ZmbcWasmDecoder.newStreaming(hb, entries);
        self.postMessage({ id, type: "stateReset" });
        break;
      }

      default:
        self.postMessage({ id, type: "error", message: `Unknown message type: ${type}` });
    }
  } catch (e: any) {
    self.postMessage({ id, type: "error", message: e.message ?? String(e) });
  }
};
