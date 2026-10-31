/**
 * Browser-side Opus pre-encode for the web transcoder.
 *
 * libopus cannot compile to wasm32, so when the upload page's audio-codec
 * switch selects Opus the packetisation happens HERE (WebCodecs
 * `AudioEncoder`, i.e. the browser's own libopus) and the wasm encoder only
 * muxes the finished raw packets into the per-GOP Opus packet tables via
 * `encode_avi_with_audio_codec`.
 *
 * The pipeline mirrors the native encoder's `encode_gop_opus_raw` byte for
 * byte (see `zmbc-encoder/src/audio.rs`):
 *
 *  1. Demux the AVI's `..wb`/`..bd` audio chunks into one 16-bit PCM
 *     buffer, partitioned per video frame with the same rational-framerate
 *     cumulative floor math as `zmbc-core::compute_pcm_frame_offsets` (mirrored in
 *     `computePcmFrameOffsets` below).
 *  2. Per GOP: concatenate the GOP's PCM, resample to the canonical
 *     48 kHz when the source rate differs — seeding the phase from the
 *     GOP's absolute input position so a GOP encoded in isolation matches
 *     a single file-spanning pass (`Resampler`, a faithful port of the
 *     native `audio::Resampler`).
 *  3. Pad with silence / truncate to the GOP's exact 48 kHz timeline span
 *     (`targetSamples`), then encode fixed 20 ms packets with a FRESH
 *     `AudioEncoder` per GOP (the native path also creates one libopus
 *     encoder per GOP; prediction state never crosses GOP boundaries).
 *  4. Emit `{ header, gops: [{ samples, packetsB64, lens }] }` — one table
 *     per GOP. Tables are sized `ceil((samples + preSkip) / 960)`
 *     (`packetsForSpan`); `preSkip` is parsed from the encoder's own
 *     OpusHead description, exactly what the decoder will read back.
 *
 * The wasm side re-validates every table (`OpusGopsInput::validate`) and
 * rejects a mismatched count loudly, so drift between this port and the
 * Rust math can never produce a silently broken file.
 */

/** Samples per channel in every Opus packet: 20 ms at 48 kHz. */
const OPUS_PACKET_SAMPLES_48K = 960;

/** Canonical Opus sample rate. */
export const OPUS_SAMPLE_RATE = 48000;

/** Default Opus bitrate in kbps — matches the encode farm's
 *  `concat_opus_bitrate` default so web- and farm-encoded Opus files have
 *  comparable size/quality. */
export const OPUS_BITRATE_KBPS = 128;

/** Clamp the user-facing Opus bitrate to the WebCodecs/libopus range used by
 * the encoder controls. */
export function clampOpusBitrateKbps(value: number): number {
  return Math.min(256, Math.max(32, Math.round(value)));
}

/** Exact rational-framerate cumulative sample count — mirror of
 *  `zmbc-core::cumulative_samples`. `rate·den·frame` fits f64 exactly for
 *  any realistic capture. */
export function cumulativeSamples(frame: number, num: number, den: number, rate: number): number {
  if (num === 0 || den === 0) return 0;
  return Math.floor((rate * den * frame) / num);
}

/** Partition `totalSamples` interleaved PCM samples into per-video-frame
 *  `(start, end)` offsets — mirror of
 *  `zmbc-core::compute_pcm_frame_offsets` (rational-framerate audio
 *  sample math, surplus tail attached to the last frame). */
export function computePcmFrameOffsets(
  totalSamples: number,
  fpsNum: number,
  fpsDen: number,
  sampleRate: number,
): Array<[number, number]> {
  if (fpsNum === 0 || fpsDen === 0) return [];
  const out: Array<[number, number]> = [];
  let n = 0;
  for (;;) {
    const start = cumulativeSamples(n, fpsNum, fpsDen, sampleRate);
    if (start >= totalSamples) break;
    const end = Math.min(cumulativeSamples(n + 1, fpsNum, fpsDen, sampleRate), totalSamples);
    out.push([start, end]);
    n++;
  }
  if (out.length > 0) out[out.length - 1][1] = totalSamples;
  return out;
}

/**
 * Stateful linear-interpolation resampler for interleaved s16le PCM —
 * faithful TS port of the native `audio::Resampler` (`zmbc-encoder/src/audio.rs`).
 *
 * Phase is a pure function of the absolute input position (`atInputOffset`
 * seeds the ceil-aligned phase), and each output sample reads
 * `phase + j·ratio` directly — never accumulated — so a GOP encoded in
 * isolation lands on the same phase a single file-spanning pass would
 * have produced.
 */
export class Resampler {
  private readonly channels: number;
  private readonly ratio: number;
  private phase: number;

  constructor(srcRate: number, dstRate: number, channels: number, inputFramesBefore = 0) {
    this.channels = channels;
    this.ratio = srcRate / dstRate;
    this.phase =
      inputFramesBefore === 0 || this.ratio <= 0
        ? 0
        : (() => {
            const i = inputFramesBefore;
            const j0 = Math.ceil(i / this.ratio);
            return Math.max(0, j0 * this.ratio - i);
          })();
  }

  process(input: Int16Array): Int16Array {
    const srcFrames = Math.floor(input.length / this.channels);
    if (srcFrames === 0) return new Int16Array(0);
    const ch = this.channels;
    const out: number[] = [];
    let j = 0;
    for (;;) {
      const pos = this.phase + j * this.ratio;
      if (pos >= srcFrames) break;
      const floor = Math.floor(pos);
      const frac = pos - floor;
      const ceil = Math.min(floor + 1, srcFrames - 1);
      for (let c = 0; c < ch; c++) {
        const a = input[floor * ch + c];
        const b = input[ceil * ch + c];
        out.push(Math.round(a + (b - a) * frac));
      }
      j++;
    }
    // Carry the sub-frame remainder into the next chunk.
    this.phase = Math.max(0, this.phase + j * this.ratio - srcFrames);
    return Int16Array.from(out);
  }
}

/** Concatenated raw Opus packets + per-packet byte lengths for one GOP. */
export interface EncodedOpusGop {
  /** 48 kHz samples per channel this GOP's audio covers. */
  samples: number;
  packets: Uint8Array;
  lens: number[];
}

/** The per-GOP packet tables, serialized for `encode_avi_with_audio_codec`. */
export interface OpusAudioJson {
  header: { preSkip: number; sourceSampleRate: number; channels: number };
  gops: Array<{ samples: number; packetsB64: string; lens: number[] }>;
}

/** Parse the pre-skip out of an OpusHead `description` — u16 LE at offset
 *  10 per RFC 7845 §5.1 (after the 8-byte magic + version + channel count;
 *  offsets 12-15 are the input sample rate). */
export function opusPreSkipFromDescription(desc: ArrayBuffer | Uint8Array | null): number {
  if (!desc) return 0;
  const bytes = desc instanceof Uint8Array ? desc : new Uint8Array(desc);
  if (bytes.length < 12) return 0;
  return bytes[10] | (bytes[11] << 8);
}

/** Check `AudioEncoder` + Opus support before offering the switch. */
export async function webCodecsOpusEncodeSupported(bitrateKbps = OPUS_BITRATE_KBPS): Promise<boolean> {
  if (typeof AudioEncoder === "undefined") return false;
  try {
    const support = await AudioEncoder.isConfigSupported({
      codec: "opus",
      sampleRate: OPUS_SAMPLE_RATE,
      numberOfChannels: 2,
      bitrate: clampOpusBitrateKbps(bitrateKbps) * 1000,
    });
    return support.supported === true;
  } catch {
    return false;
  }
}

/** Minimal AVI walker: counts non-empty `00dc`/`00db` video chunks
 *  (mirroring the wasm encoder's skip of DOSBox "screen unchanged"
 *  markers), concatenates `..wb`/`..bd` audio payloads, and reads the
 *  video stream's rational framerate out of the `strh`. */
export function demuxAviStreams(
  avi: Uint8Array,
): { videoFrames: number; audio: Uint8Array; fpsNum: number; fpsDen: number } {
  const view = new DataView(avi.buffer, avi.byteOffset, avi.byteLength);
  let videoFrames = 0;
  const audioParts: Uint8Array[] = [];
  let fpsNum = 0;
  let fpsDen = 0;

  // Recursive RIFF walk (LIST chunks nest).
  const walk = (start: number, end: number): void => {
    let off = start;
    while (off + 8 <= end) {
      const tag = String.fromCharCode(avi[off], avi[off + 1], avi[off + 2], avi[off + 3]);
      const size = view.getUint32(off + 4, true);
      const body = off + 8;
      const bodyEnd = Math.min(body + size, end);
      if (tag === "LIST" || tag === "RIFF") {
        if (body + 4 <= bodyEnd) walk(body + 4, bodyEnd); // skip the list-type fourcc
      } else if (tag === "00dc" || tag === "00db") {
        if (size > 0) videoFrames++;
      } else if (tag.endsWith("wb") || tag.endsWith("bd")) {
        audioParts.push(avi.slice(body, bodyEnd));
      } else if (tag === "strh") {
        // fccType "vids" → dwScale (offset 20) / dwRate (offset 24) is the
        // video stream's rational framerate (rate/scale fps).
        if (
          body + 28 <= bodyEnd &&
          String.fromCharCode(avi[body], avi[body + 1], avi[body + 2], avi[body + 3]) === "vids"
        ) {
          fpsDen = view.getUint32(body + 20, true);
          fpsNum = view.getUint32(body + 24, true);
        }
      }
      off = body + size + (size % 2); // chunks are word-aligned
    }
  };
  walk(0, avi.length);

  const totalAudio = audioParts.reduce((n, p) => n + p.length, 0);
  const audio = new Uint8Array(totalAudio);
  let pos = 0;
  for (const p of audioParts) {
    audio.set(p, pos);
    pos += p.length;
  }
  return { videoFrames, audio, fpsNum, fpsDen };
}

/** Build a fresh `AudioEncoder` collecting exactly one raw packet per
 *  output chunk. `onDescription` captures the OpusHead the platform
 *  attaches to the first output chunk's metadata. */
function makeOpusEncoder(
  channels: number,
  packets: Uint8Array[],
  onDescription: (desc: Uint8Array) => void,
  opusBitrateKbps: number,
): AudioEncoder {
  const enc = new AudioEncoder({
    output: (chunk, meta) => {
      if (meta?.decoderConfig?.description) {
        const d = meta.decoderConfig.description;
        onDescription(d instanceof Uint8Array ? d : new Uint8Array(d as ArrayBuffer));
      }
      const data = new Uint8Array(chunk.byteLength);
      chunk.copyTo(data);
      packets.push(data);
    },
    error: (e) => {
      throw new Error(`AudioEncoder error: ${e.message ?? String(e)}`);
    },
  });
  enc.configure({
    codec: "opus",
    sampleRate: OPUS_SAMPLE_RATE,
    numberOfChannels: channels,
    bitrate: opusBitrateKbps * 1000,
    opus: { frameDuration: 20000 } as OpusEncoderConfig,
  });
  return enc;
}

/** Encode one GOP's interleaved s16 PCM (at `sourceRate`) into raw Opus
 *  packets. `gopStartFrame`/fps seed the resampler phase and size the
 *  timeline span exactly as the native encoder does. Returns `null` for a
 *  zero-sample GOP (matches the native `GopAudioStream::default()` path). */
async function encodeGopOpus(
  pcm: Int16Array,
  gopStartFrame: number,
  framesInGop: number,
  fpsNum: number,
  fpsDen: number,
  sourceRate: number,
  channels: number,
  preSkip: number,
  opusBitrateKbps: number,
): Promise<EncodedOpusGop | null> {
  const ch = channels;
  const gopStart48 = cumulativeSamples(gopStartFrame, fpsNum, fpsDen, OPUS_SAMPLE_RATE);
  const gopEnd48 = cumulativeSamples(gopStartFrame + framesInGop, fpsNum, fpsDen, OPUS_SAMPLE_RATE);
  const targetSamples = Math.max(0, gopEnd48 - gopStart48);
  if (targetSamples === 0) return null;

  // ── Resample to 48 kHz, phase-correct for this GOP's position ──
  let resampled: Int16Array;
  if (sourceRate === OPUS_SAMPLE_RATE) {
    resampled = pcm;
  } else if (gopStartFrame === 0) {
    resampled = new Resampler(sourceRate, OPUS_SAMPLE_RATE, ch, 0).process(pcm);
  } else {
    const sourceFramesBefore = cumulativeSamples(gopStartFrame, fpsNum, fpsDen, sourceRate);
    resampled = new Resampler(sourceRate, OPUS_SAMPLE_RATE, ch, sourceFramesBefore).process(pcm);
  }

  // The GOP's timeline slot is authoritative: pad with silence when the
  // source ran short of its video, truncate when it overshoots (native:
  // `pcm.resize(samples * chan, 0)`).
  if (resampled.length < targetSamples * ch) {
    const padded = new Int16Array(targetSamples * ch);
    padded.set(resampled);
    resampled = padded;
  } else if (resampled.length > targetSamples * ch) {
    resampled = resampled.slice(0, targetSamples * ch);
  }

  const packetCount = Math.ceil((targetSamples + preSkip) / OPUS_PACKET_SAMPLES_48K);

  const packets: Uint8Array[] = [];
  let capturedDesc: Uint8Array | null = null;
  const enc = makeOpusEncoder(ch, packets, (d) => {
    if (!capturedDesc) capturedDesc = d;
  }, opusBitrateKbps);

  const planeSamples = OPUS_PACKET_SAMPLES_48K;
  for (let p = 0; p < packetCount; p++) {
    // Clamped to the end: trailing flush packets begin past the PCM and
    // carry nothing but zeros — their job is to shift the encoder's delay
    // line out (native zero-fills the same way).
    const start = Math.min(p * planeSamples * ch, resampled.length);
    const avail = Math.min(resampled.length - start, planeSamples * ch);
    const planar = new Float32Array(planeSamples * ch);
    for (let c = 0; c < ch; c++) {
      for (let s = 0; s < planeSamples; s++) {
        const idx = start + s * ch + c;
        planar[c * planeSamples + s] = idx < start + avail ? resampled[idx] / 32768 : 0;
      }
    }
    enc.encode(
      new AudioData({
        format: "f32-planar",
        sampleRate: OPUS_SAMPLE_RATE,
        numberOfFrames: planeSamples,
        numberOfChannels: ch,
        timestamp: (p * planeSamples * 1e6) / OPUS_SAMPLE_RATE,
        data: planar,
      }),
    );
  }
  await enc.flush();
  enc.close();
  // Chrome emits one packet per 960-sample chunk, then flush() emits a final
  // delay-tail packet — pure redundancy: the first K packets decode to
  // K×960 − preSkip ≥ samples, covering the whole GOP. Drop it so the table
  // matches the Opus packet table's packets_for_span.
  if (packets.length === packetCount + 1) packets.pop();
  if (packets.length === 0) return null;
  if (packets.length !== packetCount) {
    throw new Error(
      `Opus encoder emitted ${packets.length} packets for a ${targetSamples}-sample GOP ` +
        `(expected ${packetCount} = ceil((samples + preSkip ${preSkip}) / 960)) — ` +
        `browser encoder contract drift, refusing to write a broken file`,
    );
  }
  void capturedDesc;

  const total = packets.reduce((n, p) => n + p.length, 0);
  const concat = new Uint8Array(total);
  let pos = 0;
  const lens: number[] = [];
  for (const p of packets) {
    concat.set(p, pos);
    pos += p.length;
    lens.push(p.length);
  }
  return { samples: targetSamples, packets: concat, lens };
}

function b64Encode(bytes: Uint8Array): string {
  let binary = "";
  const CHUNK = 0x8000;
  for (let i = 0; i < bytes.length; i += CHUNK) {
    binary += String.fromCharCode(...bytes.subarray(i, i + CHUNK));
  }
  return btoa(binary);
}

export interface OpusPreencodeOptions {
  aviBytes: Uint8Array;
  gopSize: number;
  audioChannels: number;
  audioSampleRate: number;
  /** Progress fraction 0–1 across the audio pre-encode (phase 1 of 2). */
  /** Target Opus bitrate in kbps. Ignored for FLAC. */
  opusBitrateKbps?: number;
  onProgress?: (fraction: number) => void;
}

/**
 * Pre-encode the whole AVI's audio as per-GOP raw Opus packet tables.
 *
 * Returns the JSON payload for `encode_avi_with_audio_codec` plus the GOP
 * count the wasm side validates against. Phase 1 of the two-phase
 * transcode; the wasm mux runs in phase 2 with its own progress callback.
 */
export async function preencodeAviOpus(
  opts: OpusPreencodeOptions,
): Promise<{ json: string; gopCount: number; preSkip: number }> {
  const { videoFrames, audio, fpsNum, fpsDen } = demuxAviStreams(opts.aviBytes);
  if (videoFrames === 0) throw new Error("AVI contains 0 video frames");
  if (fpsNum === 0 || fpsDen === 0) throw new Error("AVI has no framerate");
  if (audio.length === 0) {
    throw new Error("AVI carries no audio chunks — Opus encode requires audio");
  }

  const frameLen = 2 * opts.audioChannels; // 16-bit PCM only (wasm gates too)
  if (audio.length % frameLen !== 0) {
    throw new Error(
      `PCM data length ${audio.length} not aligned to frame size ${frameLen} ` +
        `(${opts.audioChannels}ch × 16-bit)`,
    );
  }
  const totalSamples = audio.length / frameLen;
  const offsets = computePcmFrameOffsets(totalSamples, fpsNum, fpsDen, opts.audioSampleRate);
  // Frames the PCM ran out before are video-only (zero-span), matching how
  // the wasm encoder's `compute_pcm_frame_offsets` terminates early.
  while (offsets.length < videoFrames) offsets.push([totalSamples, totalSamples]);

  // Discover the encoder's pre-skip from its own OpusHead (see
  // `probePreSkip`); the GOP loop below sizes every table with it.
  const opusBitrateKbps = clampOpusBitrateKbps(opts.opusBitrateKbps ?? OPUS_BITRATE_KBPS);
  const preSkip = await probePreSkip(opts.audioChannels, opusBitrateKbps);

  const gopSize = Math.max(1, Math.floor(opts.gopSize));
  const gops: Array<{ samples: number; packetsB64: string; lens: number[] }> = [];
  let frame = 0;
  let gopIdx = 0;
  const totalGops = Math.ceil(videoFrames / gopSize);
  while (frame < videoFrames) {
    const framesInGop = Math.min(gopSize, videoFrames - frame);
    let start = Number.POSITIVE_INFINITY;
    let end = 0;
    for (let f = frame; f < frame + framesInGop; f++) {
      const [s, e] = offsets[f];
      start = Math.min(start, s);
      end = Math.max(end, e);
    }
    // Video-only frames contribute no PCM (empty slice), same as the wasm path.
    const bytes =
      start === end ? new Uint8Array(0) : audio.subarray(start * frameLen, end * frameLen);
    const pcm = new Int16Array(bytes.buffer, bytes.byteOffset, bytes.byteLength >> 1);

    const gop = await encodeGopOpus(
      pcm,
      frame,
      framesInGop,
      fpsNum,
      fpsDen,
      opts.audioSampleRate,
      opts.audioChannels,
      preSkip,
      opusBitrateKbps,
    );
    if (gop) {
      gops.push({ samples: gop.samples, packetsB64: b64Encode(gop.packets), lens: gop.lens });
    }
    frame += framesInGop;
    gopIdx++;
    opts.onProgress?.(gopIdx / totalGops);
  }

  if (gops.length === 0) {
    throw new Error("Opus pre-encode produced zero GOP packet tables");
  }
  const payload: OpusAudioJson = {
    header: { preSkip, sourceSampleRate: opts.audioSampleRate, channels: opts.audioChannels },
    gops,
  };
  return { json: JSON.stringify(payload), gopCount: gops.length, preSkip };
}

/**
 * `preencodeAviOpus` for several AVIs joined into one `.zmbc`: each file's GOP
 * tables, in order, in one payload. Every file must share the audio layout the
 * wasm encoder demands (same channels and sample rate), so the first file's
 * header describes them all.
 */
export async function preencodeAviOpusMany(
  files: Uint8Array[],
  opts: Omit<OpusPreencodeOptions, "aviBytes">,
): Promise<{ json: string; gopCount: number; preSkip: number }> {
  const parts: OpusAudioJson[] = [];
  for (let i = 0; i < files.length; i++) {
    const pre = await preencodeAviOpus({
      ...opts,
      aviBytes: files[i],
      onProgress: (f) => opts.onProgress?.((i + f) / files.length),
    });
    parts.push(JSON.parse(pre.json) as OpusAudioJson);
  }
  const merged: OpusAudioJson = {
    header: parts[0].header,
    gops: parts.flatMap((part) => part.gops),
  };
  return { json: JSON.stringify(merged), gopCount: merged.gops.length, preSkip: merged.header.preSkip };
}

/** Encode a throwaway packet and read the pre-skip from the OpusHead the
 *  platform attaches to the first output chunk's decoderConfig. */
async function probePreSkip(channels: number, opusBitrateKbps = OPUS_BITRATE_KBPS): Promise<number> {
  const packets: Uint8Array[] = [];
  let desc: Uint8Array | null = null;
  const enc = new AudioEncoder({
    output: (chunk, meta) => {
      if (!desc && meta?.decoderConfig?.description) {
        const d = meta.decoderConfig.description;
        desc = d instanceof Uint8Array ? d : new Uint8Array(d as ArrayBuffer);
      }
      const data = new Uint8Array(chunk.byteLength);
      chunk.copyTo(data);
      packets.push(data);
    },
    error: (e) => {
      throw new Error(`AudioEncoder error: ${e.message ?? String(e)}`);
    },
  });
  enc.configure({
    codec: "opus",
    sampleRate: OPUS_SAMPLE_RATE,
    numberOfChannels: channels,
    bitrate: opusBitrateKbps * 1000,
    opus: { frameDuration: 20000 } as OpusEncoderConfig,
  });
  const plane = new Float32Array(OPUS_PACKET_SAMPLES_48K * channels);
  enc.encode(
    new AudioData({
      format: "f32-planar",
      sampleRate: OPUS_SAMPLE_RATE,
      numberOfFrames: OPUS_PACKET_SAMPLES_48K,
      numberOfChannels: channels,
      timestamp: 0,
      data: plane,
    }),
  );
  await enc.flush();
  enc.close();
  if (!desc) {
    throw new Error(
      "AudioEncoder emitted no OpusHead description — cannot determine pre-skip for the Opus packet tables",
    );
  }
  return opusPreSkipFromDescription(desc);
}
