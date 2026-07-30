#!/usr/bin/env node
/**
 * Writes a minimal ZMBV-in-AVI fixture to disk for browser E2E testing.
 * Builds a single-frame pal8 4×1 pixel uncompressed ZMBV keyframe.
 *
 * Usage: node write-test-avi.mjs [output-path]
 * Default output: tests/fixtures/minimal.avi
 */

import { writeFileSync, mkdirSync } from "fs";
import { dirname, resolve } from "path";
import { fileURLToPath } from "url";

const __dirname = dirname(fileURLToPath(import.meta.url));
const outPath = resolve(process.argv[2] || resolve(__dirname, "minimal.avi"));

// ── RIFF chunk helpers ───────────────────────────────────────────────

function chunk(tag, payload) {
  const pad = payload.length % 2;
  const out = new Uint8Array(8 + payload.length + pad);
  out.set(tag, 0);
  new DataView(out.buffer).setUint32(4, payload.length, true);
  out.set(payload, 8);
  return out;
}

function list(listType, content) {
  const payload = new Uint8Array(4 + content.length);
  payload.set(listType, 0);
  payload.set(content, 4);
  return chunk(new Uint8Array([0x4c, 0x49, 0x53, 0x54]), payload);
}

// ── Build AVI ────────────────────────────────────────────────────────

const TAG_AVIH = new Uint8Array([0x61, 0x76, 0x69, 0x68]);
const TAG_STRH = new Uint8Array([0x73, 0x74, 0x72, 0x68]);
const TAG_STRF = new Uint8Array([0x73, 0x74, 0x72, 0x66]);
const TYPE_STRL = new Uint8Array([0x73, 0x74, 0x72, 0x6c]);
const TYPE_HDRL = new Uint8Array([0x68, 0x64, 0x72, 0x6c]);
const TYPE_MOVI = new Uint8Array([0x6d, 0x6f, 0x76, 0x69]);
const TAG_00DC = new Uint8Array([0x30, 0x30, 0x64, 0x63]);
const TAG_AVI  = new Uint8Array([0x41, 0x56, 0x49, 0x20]);
const TAG_RIFF = new Uint8Array([0x52, 0x49, 0x46, 0x46]);

// avih (56 bytes)
const avih = new Uint8Array(56);
new DataView(avih.buffer).setUint32(0, 25_000, true); // microsec_per_frame = 25ms = 40fps (was 40fps)

// strh (56 bytes) — video stream header
const strh = new Uint8Array(56);
strh.set([0x76, 0x69, 0x64, 0x73], 0); // fccType = "vids"
strh.set([0x5a, 0x4d, 0x42, 0x56], 4); // fccHandler = "ZMBV"
new DataView(strh.buffer).setUint32(20, 1, true);  // dwScale
new DataView(strh.buffer).setUint32(24, 60, true); // dwRate = 60

// strf (40 bytes) — BITMAPINFOHEADER
const strf = new Uint8Array(40);
new DataView(strf.buffer).setUint32(0, 40, true);    // biSize
new DataView(strf.buffer).setInt32(4, 4, true);       // biWidth = 4
new DataView(strf.buffer).setInt32(8, 1, true);       // biHeight = 1
new DataView(strf.buffer).setUint16(14, 8, true);     // biBitCount = 8
strf.set([0x5a, 0x4d, 0x42, 0x56], 16);              // biCompression = "ZMBV"

// ZMBV keyframe: uncompressed pal8, 4×1 pixels
const zmbvHdr = new Uint8Array([0x01, 0, 1, 0, 4, 4, 4]); // keyframe, ver=0.1, uncomp, pal8, bw=4, bh=4
const palette = new Uint8Array(768);
palette[0] = 255; palette[1] = 0;   palette[2] = 0;      // red
palette[3] = 0;   palette[4] = 255; palette[5] = 0;      // green
palette[6] = 0;   palette[7] = 0;   palette[8] = 255;    // blue
palette[9] = 255; palette[10] = 255; palette[11] = 255;  // white
const pixels = new Uint8Array([0, 1, 2, 3]);

const frame = new Uint8Array(zmbvHdr.length + palette.length + pixels.length);
frame.set(zmbvHdr, 0);
frame.set(palette, zmbvHdr.length);
frame.set(pixels, zmbvHdr.length + palette.length);

// Assemble AVI
const strlList = list(TYPE_STRL, new Uint8Array([
  ...chunk(TAG_STRH, strh),
  ...chunk(TAG_STRF, strf),
]));
const hdrl = list(TYPE_HDRL, new Uint8Array([
  ...chunk(TAG_AVIH, avih),
  ...strlList,
]));
const movi = list(TYPE_MOVI, chunk(TAG_00DC, frame));

const form = new Uint8Array(4 + hdrl.length + movi.length);
form.set(TAG_AVI, 0);
form.set(hdrl, 4);
form.set(movi, 4 + hdrl.length);

const avi = chunk(TAG_RIFF, form);

// Write to disk
mkdirSync(dirname(outPath), { recursive: true });
writeFileSync(outPath, avi);
console.log(`Wrote ${avi.length} bytes to ${outPath}`);
