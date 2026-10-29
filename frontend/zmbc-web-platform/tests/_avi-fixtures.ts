/**
 * Shared AVI fixture builders for zmbc-web-platform tests.
 *
 * Builds valid AVI byte arrays containing ZMBV video streams so encoder
 * tests can exercise the wasm `encode_avi` / `probe_avi_details` API
 * without external fixture files.
 *
 * Imported by:
 *   - `encode.test.ts`           (wasm encoder API tests)
 *   - `encode-storage-e2e.test.ts` (encode → store → retrieve E2E)
 */

// ── RIFF chunk helpers ───────────────────────────────────────────────

export const TAG_RIFF = new Uint8Array([0x52, 0x49, 0x46, 0x46]); // "RIFF"
export const TAG_LIST = new Uint8Array([0x4c, 0x49, 0x53, 0x54]); // "LIST"
export const TAG_00DC = new Uint8Array([0x30, 0x30, 0x64, 0x63]); // "00dc"
export const TAG_01WB = new Uint8Array([0x30, 0x31, 0x77, 0x62]); // "01wb"
export const TAG_AVIH = new Uint8Array([0x61, 0x76, 0x69, 0x68]); // "avih"
export const TAG_STRH = new Uint8Array([0x73, 0x74, 0x72, 0x68]); // "strh"
export const TAG_STRF = new Uint8Array([0x73, 0x74, 0x72, 0x66]); // "strf"
export const TYPE_HDRL = new Uint8Array([0x68, 0x64, 0x72, 0x6c]); // "hdrl"
export const TYPE_STRL = new Uint8Array([0x73, 0x74, 0x72, 0x6c]); // "strl"
export const TYPE_MOVI = new Uint8Array([0x6d, 0x6f, 0x76, 0x69]); // "movi"
export const TAG_AVI  = new Uint8Array([0x41, 0x56, 0x49, 0x20]); // "AVI "

/** Write a RIFF chunk: tag + u32le size + payload + optional pad byte. */
export function chunk(tag: Uint8Array, payload: Uint8Array): Uint8Array {
  const pad = payload.length % 2;
  const out = new Uint8Array(8 + payload.length + pad);
  out.set(tag, 0);
  new DataView(out.buffer).setUint32(4, payload.length, true);
  out.set(payload, 8);
  return out;
}

/** Write a LIST chunk: "LIST" + list-type + contents. */
export function list(listType: Uint8Array, content: Uint8Array): Uint8Array {
  const payload = new Uint8Array(4 + content.length);
  payload.set(listType, 0);
  payload.set(content, 4);
  return chunk(TAG_LIST, payload);
}

// ── Common AVI header structures ─────────────────────────────────────

/** Build the AVI header section (avih + strh + strf) for a ZMBV video at
 *  60 fps, 4×1 by default. Returns the raw bytes of the full `hdrl` LIST. */
export function buildAviHdrl(width = 4, height = 1): Uint8Array {
  const avih = new Uint8Array(56);
  new DataView(avih.buffer).setUint32(0, 25_000, true); // microsec_per_frame

  const strh = new Uint8Array(56);
  strh.set([0x76, 0x69, 0x64, 0x73], 0); // fccType = "vids"
  strh.set([0x5a, 0x4d, 0x42, 0x56], 4); // fccHandler = "ZMBV"
  new DataView(strh.buffer).setUint32(20, 1, true);  // dwScale = 1
  new DataView(strh.buffer).setUint32(24, 60, true); // dwRate = 60

  const strf = new Uint8Array(40);
  new DataView(strf.buffer).setUint32(0, 40, true);    // biSize
  new DataView(strf.buffer).setInt32(4, width, true);   // biWidth
  new DataView(strf.buffer).setInt32(8, height, true);  // biHeight
  new DataView(strf.buffer).setUint16(14, 8, true);     // biBitCount = 8
  strf.set([0x5a, 0x4d, 0x42, 0x56], 16);              // biCompression = "ZMBV"

  const strlList = list(TYPE_STRL, new Uint8Array([...chunk(TAG_STRH, strh), ...chunk(TAG_STRF, strf)]));
  return list(TYPE_HDRL, new Uint8Array([...chunk(TAG_AVIH, avih), ...strlList]));
}

// ── ZMBV keyframe payloads ──────────────────────────────────────────

/** Build a single uncompressed ZMBV keyframe payload (pal8, 4×1, 4 colours)
 *  suitable for use as a `00dc` chunk payload. */
export function buildZmbvKeyframe(): Uint8Array {
  const header = new Uint8Array([0x01, 0, 1, 0, 4, 4, 4]); // keyframe, ver=0.1, uncomp, pal8, bw=4, bh=4
  const palette = new Uint8Array(768);
  palette[0] = 255; palette[1] = 0;   palette[2] = 0;     // entry 0: red
  palette[3] = 0;   palette[4] = 255; palette[5] = 0;     // entry 1: green
  palette[6] = 0;   palette[7] = 0;   palette[8] = 255;   // entry 2: blue
  palette[9] = 255; palette[10] = 255; palette[11] = 255; // entry 3: white

  const pixels = new Uint8Array([0, 1, 2, 3]);

  const out = new Uint8Array(header.length + palette.length + pixels.length);
  out.set(header, 0);
  out.set(palette, header.length);
  out.set(pixels, header.length + palette.length);
  return out;
}

/** Build a single uncompressed ZMBV keyframe payload (RGB565, 4×2, 8 colours). */
export function buildRgb565Keyframe(): Uint8Array {
  const header = new Uint8Array([0x01, 0, 1, 0, 6, 1, 1]); // uncompressed rgb565
  const pixels = new Uint8Array([
    0x00, 0xF8, // red    (0xF800)
    0xE0, 0x07, // green  (0x07E0)
    0x1F, 0x00, // blue   (0x001F)
    0xFF, 0xFF, // white  (0xFFFF)
    0x00, 0x00, // black  (0x0000)
    0xE0, 0xFF, // yellow (0xFFE0)
    0xFF, 0x07, // cyan   (0x07FF)
    0x1F, 0xF8, // magenta(0xF81F)
  ]);

  const out = new Uint8Array(header.length + pixels.length);
  out.set(header, 0);
  out.set(pixels, header.length);
  return out;
}

/** Build an AVI header section with BITMAPINFOHEADER.biBitCount = 32
 *  (the misleading value ffmpeg/DOSBox writes), but 4×2 dimensions. */
export function buildAviHdrlBitcount32(): Uint8Array {
  const avih = new Uint8Array(56);
  new DataView(avih.buffer).setUint32(0, 25_000, true);

  const strh = new Uint8Array(56);
  strh.set([0x76, 0x69, 0x64, 0x73], 0); // fccType = "vids"
  strh.set([0x5a, 0x4d, 0x42, 0x56], 4); // fccHandler = "ZMBV"
  new DataView(strh.buffer).setUint32(20, 1, true);
  new DataView(strh.buffer).setUint32(24, 60, true);

  const strf = new Uint8Array(40);
  new DataView(strf.buffer).setUint32(0, 40, true);
  new DataView(strf.buffer).setInt32(4, 4, true);
  new DataView(strf.buffer).setInt32(8, 2, true);
  new DataView(strf.buffer).setUint16(14, 32, true);    // biBitCount = 32 — misleading!
  strf.set([0x5a, 0x4d, 0x42, 0x56], 16);

  const strlList = list(
    TYPE_STRL,
    new Uint8Array([...chunk(TAG_STRH, strh), ...chunk(TAG_STRF, strf)]),
  );
  return list(TYPE_HDRL, new Uint8Array([...chunk(TAG_AVIH, avih), ...strlList]));
}

/** An integer-scaled pal8 capture: `width × height` frames that are a
 *  `scale`× nearest-neighbour upscale of a `width/scale × height/scale`
 *  framebuffer.
 *
 *  The base varies per pixel (a seven-shade diagonal weave), so every
 *  `scale`-sized block is uniform while any larger block is not: the content
 *  detector reads exactly `scale`, which is what a capture of a 2×/3×/4×-zoomed
 *  DOS screen looks like. The weave is deliberately not a column stripe — the
 *  solid-frame check samples with a stride that can alias against a striped
 *  pattern. Frames are uncompressed ZMBV keyframes, each its own GOP.
 */
export function buildScaledAvi(
  width: number,
  height: number,
  scale: number,
  frames = 2,
): Uint8Array {
  const palette = new Uint8Array(768);
  for (let i = 0; i < 7; i++) {
    palette[i * 3] = i * 36;      // seven distinguishable greys
    palette[i * 3 + 1] = i * 36;
    palette[i * 3 + 2] = i * 36;
  }

  const pixels = new Uint8Array(width * height);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const bx = Math.floor(x / scale);
      const by = Math.floor(y / scale);
      pixels[y * width + x] = (bx + 3 * by) % 7;
    }
  }

  // keyframe, v0.1, uncompressed, fmt 4 (8 bpp), 8×8 blocks.
  const header = new Uint8Array([0x01, 0, 1, 0, 4, 8, 8]);
  const payload = new Uint8Array(header.length + palette.length + pixels.length);
  payload.set(header, 0);
  payload.set(palette, header.length);
  payload.set(pixels, header.length + palette.length);

  const frameChunk = chunk(TAG_00DC, payload);
  const moviContent = new Uint8Array(frameChunk.length * frames);
  for (let i = 0; i < frames; i++) moviContent.set(frameChunk, i * frameChunk.length);

  const hdrl = buildAviHdrl(width, height);
  const movi = list(TYPE_MOVI, moviContent);
  const form = new Uint8Array(4 + hdrl.length + movi.length);
  form.set(TAG_AVI, 0);
  form.set(hdrl, 4);
  form.set(movi, 4 + hdrl.length);
  return chunk(TAG_RIFF, form);
}

// ── Complete AVI fixture builders ────────────────────────────────────

/** Build a minimal valid AVI with a single uncompressed ZMBV keyframe
 *  (pal8, 4×1 pixels). Returns the raw AVI bytes. */
export function buildMinimalAvi(): Uint8Array {
  const hdrl = buildAviHdrl();
  const frame = buildZmbvKeyframe();
  const movi = list(TYPE_MOVI, chunk(TAG_00DC, frame));

  const form = new Uint8Array(4 + hdrl.length + movi.length);
  form.set(TAG_AVI, 0);
  form.set(hdrl, 4);
  form.set(movi, 4 + hdrl.length);

  return chunk(TAG_RIFF, form);
}

/** Build a multi-frame AVI containing `count` copies of the same ZMBV
 *  keyframe. Useful for testing multi-GOP encoding. */
export function buildMultiFrameAvi(count: number): Uint8Array {
  const hdrl = buildAviHdrl();
  const frame = buildZmbvKeyframe();

  const frameChunk = chunk(TAG_00DC, frame);
  const moviContent = new Uint8Array(frameChunk.length * count);
  for (let i = 0; i < count; i++) {
    moviContent.set(frameChunk, i * frameChunk.length);
  }

  const movi = list(TYPE_MOVI, moviContent);
  const form = new Uint8Array(4 + hdrl.length + movi.length);
  form.set(TAG_AVI, 0);
  form.set(hdrl, 4);
  form.set(movi, 4 + hdrl.length);

  return chunk(TAG_RIFF, form);
}

/** `buildMultiFrameAvi(count)` plus a PCM audio stream: every video chunk is
 *  followed by a short `01wb` chunk of 44.1 kHz stereo silence.
 *
 * The silent fixtures drive the no-audio encode path, which has no separate
 * audio pass — testing the upload portal's per-pass progress needs a capture
 * whose audio is actually encoded (`AudioEncoder` for the Opus path).
 */
export function buildMultiFrameAviWithAudio(count: number, samplesPerChunk = 441): Uint8Array {
  const vStrh = new Uint8Array(56);
  vStrh.set([0x76, 0x69, 0x64, 0x73], 0);
  vStrh.set([0x5a, 0x4d, 0x42, 0x56], 4);
  new DataView(vStrh.buffer).setUint32(20, 1, true);
  new DataView(vStrh.buffer).setUint32(24, 60, true);

  const vStrf = new Uint8Array(40);
  new DataView(vStrf.buffer).setUint32(0, 40, true);
  new DataView(vStrf.buffer).setInt32(4, 4, true);
  new DataView(vStrf.buffer).setInt32(8, 1, true);
  new DataView(vStrf.buffer).setUint16(14, 8, true);
  vStrf.set([0x5a, 0x4d, 0x42, 0x56], 16);

  const aStrh = new Uint8Array(56);
  aStrh.set([0x61, 0x75, 0x64, 0x73], 0);
  aStrh.set([0x01, 0x00, 0x00, 0x00], 4);
  new DataView(aStrh.buffer).setUint32(20, 1, true);
  new DataView(aStrh.buffer).setUint32(24, 44100, true);

  const aStrf = new Uint8Array(18);
  new DataView(aStrf.buffer).setUint16(0, 1, true);
  new DataView(aStrf.buffer).setUint16(2, 2, true);
  new DataView(aStrf.buffer).setUint32(4, 44100, true);
  new DataView(aStrf.buffer).setUint32(8, 176400, true);
  new DataView(aStrf.buffer).setUint16(12, 4, true);
  new DataView(aStrf.buffer).setUint16(14, 16, true);

  const avih = new Uint8Array(56);
  new DataView(avih.buffer).setUint32(0, 25_000, true);

  const vStrl = list(TYPE_STRL, new Uint8Array([
    ...chunk(TAG_STRH, vStrh), ...chunk(TAG_STRF, vStrf),
  ]));
  const aStrl = list(TYPE_STRL, new Uint8Array([
    ...chunk(TAG_STRH, aStrh), ...chunk(TAG_STRF, aStrf),
  ]));
  const hdrl = list(TYPE_HDRL, new Uint8Array([
    ...chunk(TAG_AVIH, avih), ...vStrl, ...aStrl,
  ]));

  const frameChunk = chunk(TAG_00DC, buildZmbvKeyframe());
  const audioChunk = chunk(TAG_01WB, new Uint8Array(samplesPerChunk * 4));
  const perFrame = frameChunk.length + audioChunk.length;
  const moviContent = new Uint8Array(perFrame * count);
  for (let i = 0; i < count; i++) {
    moviContent.set(frameChunk, i * perFrame);
    moviContent.set(audioChunk, i * perFrame + frameChunk.length);
  }

  const movi = list(TYPE_MOVI, moviContent);
  const form = new Uint8Array(4 + hdrl.length + movi.length);
  form.set(TAG_AVI, 0);
  form.set(hdrl, 4);
  form.set(movi, 4 + hdrl.length);

  return chunk(TAG_RIFF, form);
}

/** Build an AVI containing DOSBox-style zero-length video chunks.
 *
 * Real DOSBox captures write empty `00dc` chunks ("screen unchanged"
 * markers) when the frame is identical to the previous one. ffmpeg's AVI
 * demuxer drops them entirely; the WASM encoder must do the same or the
 * ZMBV decoder fails with EmptyFrame ("empty frame payload").
 *
 * Chunk layout: keyframe → EMPTY 00dc → keyframe (3 chunks, 2 real frames).
 * The expected frame_count after the skip fix is 2, matching ffmpeg.
 */
export function buildAviWithEmptyChunks(): Uint8Array {
  const hdrl = buildAviHdrl();
  const frame = buildZmbvKeyframe();
  const empty = new Uint8Array(0);

  const movi = list(TYPE_MOVI, new Uint8Array([
    ...chunk(TAG_00DC, frame),
    ...chunk(TAG_00DC, empty), // zero-length "screen unchanged" marker
    ...chunk(TAG_00DC, frame),
  ]));

  const form = new Uint8Array(4 + hdrl.length + movi.length);
  form.set(TAG_AVI, 0);
  form.set(hdrl, 4);
  form.set(movi, 4 + hdrl.length);

  return chunk(TAG_RIFF, form);
}

/** Build a degenerate AVI where every video chunk is zero-length.
 *
 * Edge case for the empty-chunk fix: an all-empty video stream has zero
 * real frames. `probe_avi_details` must report `frame_count = 0` (and
 * `encode_avi` must fail cleanly with "AVI contains 0 video frames"
 * rather than panicking).
 */
export function buildAviAllEmptyChunks(): Uint8Array {
  const hdrl = buildAviHdrl();
  const empty = new Uint8Array(0);

  const movi = list(TYPE_MOVI, new Uint8Array([
    ...chunk(TAG_00DC, empty),
    ...chunk(TAG_00DC, empty),
  ]));

  const form = new Uint8Array(4 + hdrl.length + movi.length);
  form.set(TAG_AVI, 0);
  form.set(hdrl, 4);
  form.set(movi, 4 + hdrl.length);

  return chunk(TAG_RIFF, form);
}

/** Build a minimal AVI with a ZMBV video stream and a PCM audio stream.
 *
 * Video: pal8 4×1, 60 fps, single uncompressed keyframe
 * Audio: PCM 16-bit, stereo, 44100 Hz, single short audio chunk
 */
export function buildAviWithAudio(): Uint8Array {
  const vStrh = new Uint8Array(56);
  vStrh.set([0x76, 0x69, 0x64, 0x73], 0);
  vStrh.set([0x5a, 0x4d, 0x42, 0x56], 4);
  new DataView(vStrh.buffer).setUint32(20, 1, true);
  new DataView(vStrh.buffer).setUint32(24, 60, true);

  const vStrf = new Uint8Array(40);
  new DataView(vStrf.buffer).setUint32(0, 40, true);
  new DataView(vStrf.buffer).setInt32(4, 4, true);
  new DataView(vStrf.buffer).setInt32(8, 1, true);
  new DataView(vStrf.buffer).setUint16(14, 8, true);
  vStrf.set([0x5a, 0x4d, 0x42, 0x56], 16);

  const aStrh = new Uint8Array(56);
  aStrh.set([0x61, 0x75, 0x64, 0x73], 0);
  aStrh.set([0x01, 0x00, 0x00, 0x00], 4);
  new DataView(aStrh.buffer).setUint32(20, 1, true);
  new DataView(aStrh.buffer).setUint32(24, 44100, true);

  const aStrf = new Uint8Array(18);
  new DataView(aStrf.buffer).setUint16(0, 1, true);
  new DataView(aStrf.buffer).setUint16(2, 2, true);
  new DataView(aStrf.buffer).setUint32(4, 44100, true);
  new DataView(aStrf.buffer).setUint32(8, 176400, true);
  new DataView(aStrf.buffer).setUint16(12, 4, true);
  new DataView(aStrf.buffer).setUint16(14, 16, true);

  const avih = new Uint8Array(56);
  new DataView(avih.buffer).setUint32(0, 25_000, true);

  const vStrl = list(TYPE_STRL, new Uint8Array([
    ...chunk(TAG_STRH, vStrh), ...chunk(TAG_STRF, vStrf),
  ]));
  const aStrl = list(TYPE_STRL, new Uint8Array([
    ...chunk(TAG_STRH, aStrh), ...chunk(TAG_STRF, aStrf),
  ]));
  const hdrl = list(TYPE_HDRL, new Uint8Array([
    ...chunk(TAG_AVIH, avih), ...vStrl, ...aStrl,
  ]));

  const frame = buildZmbvKeyframe();
  const pcmSamples = new Uint8Array(16);
  for (let i = 0; i < 4; i++) {
    const val = i % 2 === 0 ? 0 : 0x1000;
    new DataView(pcmSamples.buffer).setInt16(i * 2, val, true);
    new DataView(pcmSamples.buffer).setInt16(i * 2 + 8, val, true);
  }

  const movi = list(TYPE_MOVI, new Uint8Array([
    ...chunk(TAG_00DC, frame), ...chunk(TAG_01WB, pcmSamples),
  ]));

  const form = new Uint8Array(4 + hdrl.length + movi.length);
  form.set(TAG_AVI, 0);
  form.set(hdrl, 4);
  form.set(movi, 4 + hdrl.length);

  return chunk(TAG_RIFF, form);
}

/** Build a complete AVI file with a misleading biBitCount=32 header and
 *  an RGB565 (16 bpp) ZMBV keyframe. Returns the raw AVI bytes. */
export function buildRgb565Bitcount32Avi(): Uint8Array {
  const hdrl = buildAviHdrlBitcount32();
  const frame = buildRgb565Keyframe();
  const movi = list(TYPE_MOVI, chunk(TAG_00DC, frame));

  const form = new Uint8Array(4 + hdrl.length + movi.length);
  form.set(TAG_AVI, 0);
  form.set(hdrl, 4);
  form.set(movi, 4 + hdrl.length);

  return chunk(TAG_RIFF, form);
}
