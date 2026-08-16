#!/usr/bin/env node
/**
 * headless Node.js script that tests the WASM web encoder against all
 * supported ZMBV pixel formats.
 *
 * Builds synthetic uncompressed ZMBV keyframes inline for every format,
 * plus probes real AVI files from an optional input directory.
 *
 * Usage:
 *   node zmbc-web-platform/test-all-formats.mjs [options]
 *
 * Options:
 *   --wasm-dir <path>  Path to the WASM encoder package directory
 *                      (default: zmbc-web-platform/pkg-encoder)
 *   --input-dir <path> Optional directory of real .avi files for probe tests
 *                      (default: none — synthetic fixtures only)
 *
 * Exit code: 0 = all pass, 1 = any failure
 */

import fs from "fs";
import path from "path";
import { fileURLToPath } from "url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "..");

// ── CLI arg parsing ─────────────────────────────────────────────────────
const args = process.argv.slice(2);
function getArg(flag, defaultValue) {
  const idx = args.indexOf(flag);
  if (idx === -1 || idx + 1 >= args.length) return defaultValue;
  return args[idx + 1];
}
function hasFlag(flag) {
  return args.includes(flag);
}

if (hasFlag("--help") || hasFlag("-h")) {
  console.log(`Usage: node zmbc-web-platform/test-all-formats.mjs [options]

Options:
  --wasm-dir <path>   WASM encoder package directory
                      (default: zmbc-web-platform/pkg-encoder)
  --input-dir <path>  Directory with real .avi files for extra probe tests
                      (default: none)
  --help, -h          Show this help
`);
  process.exit(0);
}

const WASM_DIR = path.resolve(REPO_ROOT, getArg("--wasm-dir", "zmbc-web-platform/pkg-encoder"));
const INPUT_DIR = hasFlag("--input-dir")
  ? path.resolve(REPO_ROOT, getArg("--input-dir", ""))
  : null;

// ── WASM setup ──────────────────────────────────────────────────────────
const wasmPath = path.join(WASM_DIR, "zmbc_encoder_wasm_bg.wasm");
const jsPath   = path.join(WASM_DIR, "zmbc_encoder_wasm.js");

if (!fs.existsSync(wasmPath)) {
  console.error(`WASM binary not found: ${wasmPath}`);
  console.error(`  (use --wasm-dir to point to the pkg-encoder directory)`);
  process.exit(1);
}
if (!fs.existsSync(jsPath)) {
  console.error(`JS loader not found: ${jsPath}`);
  process.exit(1);
}

const wasmModule = new WebAssembly.Module(fs.readFileSync(wasmPath));
const encoder = (await import(jsPath));
encoder.initSync(wasmModule);
console.log(`WASM encoder loaded from: ${WASM_DIR}`);

// ── Pixel format constants ──────────────────────────────────────────────
const PF = {
  Pal8:     0x08,
  Rgb555:   0x0F,
  Rgb565:   0x10,
  Rgb888:   0x18,
  Xrgb8888: 0x20,
};
const PF_NAMES = {};
PF_NAMES[PF.Pal8]     = "Pal8";
PF_NAMES[PF.Rgb555]   = "Rgb555";
PF_NAMES[PF.Rgb565]   = "Rgb565";
PF_NAMES[PF.Rgb888]   = "Rgb888";
PF_NAMES[PF.Xrgb8888] = "Xrgb8888";
PF_NAMES[0xff]        = "unknown";

const ZMBV_FMT_TO_PF = { 4: PF.Pal8, 5: PF.Rgb555, 6: PF.Rgb565, 7: PF.Rgb888, 8: PF.Xrgb8888 };

function pfName(pf) { return PF_NAMES[pf] ?? `0x${pf.toString(16)}`; }

// ── Results tracking ────────────────────────────────────────────────────
let passed = 0, failed = 0;
function check(label, ok, detail) {
  if (ok) { passed++; console.log(`  ✅ ${label}`); }
  else    { failed++; console.log(`  ❌ ${label}: ${detail}`); }
}

// ── RIFF chunk helpers ──────────────────────────────────────────────────
const RIFF = new Uint8Array([0x52,0x49,0x46,0x46]);
const LIST = new Uint8Array([0x4c,0x49,0x53,0x54]);
const DC   = new Uint8Array([0x30,0x30,0x64,0x63]); // "00dc"
const AVIH = new Uint8Array([0x61,0x76,0x69,0x68]); // "avih"
const STRH = new Uint8Array([0x73,0x74,0x72,0x68]); // "strh"
const STRF = new Uint8Array([0x73,0x74,0x72,0x66]); // "strf"
const HDRL = new Uint8Array([0x68,0x64,0x72,0x6c]); // "hdrl"
const STRL = new Uint8Array([0x73,0x74,0x72,0x6c]); // "strl"
const MOVI = new Uint8Array([0x6d,0x6f,0x76,0x69]); // "movi"
const AVI  = new Uint8Array([0x41,0x56,0x49,0x20]); // "AVI "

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
  return chunk(LIST, payload);
}

// ── Synthetic AVI builder ───────────────────────────────────────────────
function buildSyntheticAvi(width, height, zmbvFmt, pixelData, bitCount = 32) {
  const zmbvHeader = new Uint8Array([0x01, 0, 1, 0, zmbvFmt, 1, 1]);
  const zmbvPayload = new Uint8Array(zmbvHeader.length + pixelData.length);
  zmbvPayload.set(zmbvHeader, 0);
  zmbvPayload.set(pixelData, zmbvHeader.length);

  const avih = new Uint8Array(56);
  new DataView(avih.buffer).setUint32(0, 25_000, true);

  const strh = new Uint8Array(56);
  strh.set([0x76,0x69,0x64,0x73], 0);
  strh.set([0x5a,0x4d,0x42,0x56], 4);
  new DataView(strh.buffer).setUint32(20, 1, true);
  new DataView(strh.buffer).setUint32(24, 60, true);

  const strf = new Uint8Array(40);
  new DataView(strf.buffer).setUint32(0, 40, true);
  new DataView(strf.buffer).setInt32(4, width, true);
  new DataView(strf.buffer).setInt32(8, height, true);
  new DataView(strf.buffer).setUint16(14, bitCount, true);
  strf.set([0x5a,0x4d,0x42,0x56], 16);

  const strl = list(STRL, new Uint8Array([...chunk(STRH, strh), ...chunk(STRF, strf)]));
  const hdrl = list(HDRL, new Uint8Array([...chunk(AVIH, avih), ...strl]));
  const movi = list(MOVI, chunk(DC, zmbvPayload));
  const form = new Uint8Array(4 + hdrl.length + movi.length);
  form.set(AVI, 0);
  form.set(hdrl, 4);
  form.set(movi, 4 + hdrl.length);
  return chunk(RIFF, form);
}

function buildPal8Avi(width, height, palette, pixelIndices) {
  const zmbvHeader = new Uint8Array([0x01, 0, 1, 0, 4, 8, 8]);
  const zmbvPayload = new Uint8Array(zmbvHeader.length + palette.length + pixelIndices.length);
  zmbvPayload.set(zmbvHeader, 0);
  zmbvPayload.set(palette, zmbvHeader.length);
  zmbvPayload.set(pixelIndices, zmbvHeader.length + palette.length);

  const avih = new Uint8Array(56);
  new DataView(avih.buffer).setUint32(0, 25_000, true);

  const strh = new Uint8Array(56);
  strh.set([0x76,0x69,0x64,0x73], 0);
  strh.set([0x5a,0x4d,0x42,0x56], 4);
  new DataView(strh.buffer).setUint32(20, 1, true);
  new DataView(strh.buffer).setUint32(24, 60, true);

  const strf = new Uint8Array(40);
  new DataView(strf.buffer).setUint32(0, 40, true);
  new DataView(strf.buffer).setInt32(4, width, true);
  new DataView(strf.buffer).setInt32(8, height, true);
  new DataView(strf.buffer).setUint16(14, 8, true);
  strf.set([0x5a,0x4d,0x42,0x56], 16);

  const strl = list(STRL, new Uint8Array([...chunk(STRH, strh), ...chunk(STRF, strf)]));
  const hdrl = list(HDRL, new Uint8Array([...chunk(AVIH, avih), ...strl]));
  const movi = list(MOVI, chunk(DC, zmbvPayload));
  const form = new Uint8Array(4 + hdrl.length + movi.length);
  form.set(AVI, 0);
  form.set(hdrl, 4);
  form.set(movi, 4 + hdrl.length);
  return chunk(RIFF, form);
}

// ── Synthetic pixel data builders ───────────────────────────────────────
function rgb555Pixels(w, h) {
  const bpp = 2;
  const data = new Uint8Array(w * h * bpp);
  const colors = [
    [0x00,0x7c], [0xe0,0x03], [0x1f,0x00], [0xff,0x7f],
    [0x00,0x00], [0xe0,0x7f], [0xff,0x03], [0x1f,0x7c],
  ];
  for (let i = 0; i < w * h; i++) {
    const c = colors[i % colors.length];
    data[i * bpp] = c[0];
    data[i * bpp + 1] = c[1];
  }
  return data;
}

function rgb565Pixels(w, h) {
  const bpp = 2;
  const data = new Uint8Array(w * h * bpp);
  const colors = [
    [0x00,0xf8], [0xe0,0x07], [0x1f,0x00], [0xff,0xff],
    [0x00,0x00], [0xe0,0xff], [0xff,0x07], [0x1f,0xf8],
  ];
  for (let i = 0; i < w * h; i++) {
    const c = colors[i % colors.length];
    data[i * bpp] = c[0];
    data[i * bpp + 1] = c[1];
  }
  return data;
}

function rgb888Pixels(w, h) {
  const bpp = 3;
  const data = new Uint8Array(w * h * bpp);
  const colors = [
    [0x00,0x00,0xff], [0x00,0xff,0x00], [0xff,0x00,0x00], [0xff,0xff,0xff],
    [0x00,0x00,0x00], [0x00,0xff,0xff], [0xff,0xff,0x00], [0xff,0x00,0xff],
  ];
  for (let i = 0; i < w * h; i++) {
    const c = colors[i % colors.length];
    data[i * bpp] = c[0];
    data[i * bpp + 1] = c[1];
    data[i * bpp + 2] = c[2];
  }
  return data;
}

function xrgb8888Pixels(w, h) {
  const bpp = 4;
  const data = new Uint8Array(w * h * bpp);
  const colors = [
    [0x00,0x00,0xff,0xff], [0x00,0xff,0x00,0xff], [0xff,0x00,0x00,0xff], [0xff,0xff,0xff,0xff],
    [0x00,0x00,0x00,0xff], [0x00,0xff,0xff,0xff], [0xff,0xff,0x00,0xff], [0xff,0x00,0xff,0xff],
  ];
  for (let i = 0; i < w * h; i++) {
    const c = colors[i % colors.length];
    data[i * bpp] = c[0];
    data[i * bpp + 1] = c[1];
    data[i * bpp + 2] = c[2];
    data[i * bpp + 3] = c[3];
  }
  return data;
}

function pal8Pixels(w, h) {
  const palette = new Uint8Array(768);
  palette[0] = 255; palette[1] = 0;   palette[2] = 0;    // index 0: red
  palette[3] = 0;   palette[4] = 255; palette[5] = 0;    // index 1: green
  palette[6] = 0;   palette[7] = 0;   palette[8] = 255;  // index 2: blue
  palette[9] = 255; palette[10] = 255; palette[11] = 255; // index 3: white

  const indices = new Uint8Array(w * h);
  const pattern = [0, 1, 2, 3];
  for (let i = 0; i < w * h; i++) {
    indices[i] = pattern[i % pattern.length];
  }
  return { palette, indices };
}

// ── Encode & verify a single AVI ─────────────────────────────────────────
function testEncode(label, aviBytes, expectedPf) {
  console.log(`\n--- ${label} ---`);

  const meta = encoder.probe_avi_details(aviBytes);
  check(`${label}: probe_avi_details returns metadata`, meta !== null && meta !== undefined, meta ? "ok" : "null");
  if (!meta) return;
  check(`${label}: ZMBV detection`, meta.is_zmbv, `is_zmbv=${meta.is_zmbv}`);
  console.log(`       ${meta.width}×${meta.height}, ${meta.frame_count} frames`);

  const start = Date.now();
  let zmbc;
  try {
    zmbc = encoder.encode_avi(aviBytes, 1, 19, 256);
    check(`${label}: encode_avi succeeds`, true, `${(Date.now() - start) / 1000}s`);
  } catch (e) {
    check(`${label}: encode_avi succeeds`, false, e.message);
    meta.free();
    return;
  }

  const dv = new DataView(zmbc.buffer, zmbc.byteOffset, zmbc.byteLength);
  const magic = new TextDecoder().decode(zmbc.slice(0, 4));
  check(`${label}: ZMBC magic`, magic === "ZMBC", magic);

  // The output is a chunked ZMBC file: 12-byte chunk header (name + length +
  // CRC-32C) followed by the 32-byte header content (36-byte flat header
  // minus the 4-byte MAGIC). So the flat header's PixelFormat byte (0x0A)
  // lives at file offset 12 + (0x0A - 4) = 18, and FrameCount (0x1B) at
  // 12 + (0x1B - 4) = 35.
  const outputPf = dv.getUint8(18);
  check(`${label}: pixel format = ${pfName(expectedPf)}`, outputPf === expectedPf,
    `got ${pfName(outputPf)} (0x${outputPf.toString(16)}), expected 0x${expectedPf.toString(16)}`);

  check(`${label}: frame count 1+`, dv.getUint32(35, true) >= 1,
    `frames=${dv.getUint32(35, true)}`);

  meta.free();
}

// ═══════════════════════════════════════════════════════════════════════
//  TEST MATRIX
// ═══════════════════════════════════════════════════════════════════════

console.log("=== ZMBC Web Encoder — All-Format Test ===\n");

// ── 1. Pal8 (synthetic, 8×8) ────────────────────────────────────────────
{
  const { palette, indices } = pal8Pixels(8, 8);
  testEncode("Pal8 (synthetic, 8×8, 4-colour palette)",
    buildPal8Avi(8, 8, palette, indices), PF.Pal8);
}

// ── 2. Xrgb8888 (synthetic, 4×2) ────────────────────────────────────────
testEncode("Xrgb8888 (synthetic, 4×2, biBitCount=32)",
  buildSyntheticAvi(4, 2, 8, xrgb8888Pixels(4, 2)), PF.Xrgb8888);

// ── 3. RGB565 (synthetic, 4×2) ──────────────────────────────────────────
testEncode("Rgb565 (synthetic, 4×2, biBitCount=32)",
  buildSyntheticAvi(4, 2, 6, rgb565Pixels(4, 2)), PF.Rgb565);

// ── 4. RGB555 (synthetic, 4×2) ──────────────────────────────────────────
testEncode("Rgb555 (synthetic, 4×2, biBitCount=32)",
  buildSyntheticAvi(4, 2, 5, rgb555Pixels(4, 2)), PF.Rgb555);

// ── 5. RGB888 (synthetic, 4×2) ──────────────────────────────────────────
testEncode("Rgb888 (synthetic, 4×2, biBitCount=32)",
  buildSyntheticAvi(4, 2, 7, rgb888Pixels(4, 2)), PF.Rgb888);

// ── 6. Real AVI probe tests (if --input-dir provided) ───────────────────
if (INPUT_DIR && fs.existsSync(INPUT_DIR)) {
  const files = fs.readdirSync(INPUT_DIR)
    .filter(f => f.endsWith(".avi"))
    .sort();

  for (const file of files) {
    const aviBytes = new Uint8Array(fs.readFileSync(path.join(INPUT_DIR, file)));
    const meta = encoder.probe_avi_details(aviBytes);
    check(`Real: ${file} probe`, meta !== null, meta ? `ok` : "null");
    if (meta) {
      check(`Real: ${file} ZMBV`, meta.is_zmbv, `is_zmbv=${meta.is_zmbv}`);
      check(`Real: ${file} dims`, meta.width > 0 && meta.height > 0, `${meta.width}x${meta.height}`);
      console.log(`       ${meta.width}×${meta.height}, ${meta.frame_count} frames`);
      meta.free();
    }
  }
} else {
  console.log("\n(no --input-dir provided — skipping real AVI probe tests)");
}

// ═══════════════════════════════════════════════════════════════════════
//  SUMMARY
// ═══════════════════════════════════════════════════════════════════════

console.log(`\n${"=".repeat(50)}`);
console.log(`Results: ${passed} passed, ${failed} failed`);
console.log(`${"=".repeat(50)}`);
process.exit(failed > 0 ? 1 : 0);
