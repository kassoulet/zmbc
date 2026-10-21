#!/usr/bin/env node
/**
 * Writes `zmbv-pcm.avi`, the upload page's AV1 e2e fixture: 320×240 ZMBV video
 * plus PCM audio, four seconds at 10 fps — 40 frames, i.e. two 2-second GOPs,
 * so `av1-encode.spec.ts` exercises the per-GOP worker pool and not just the
 * single-threaded fallback. The picture is static on purpose: the spec asserts
 * timestamps, GOP boundaries and ordering, so it only needs a decodable,
 * cheap-to-encode stream (the PCM track dominates the 724 KB).
 *
 * Usage (needs ffmpeg on PATH): node write-zmbv-pcm-avi.mjs [output-path]
 */
import { spawnSync } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const out = resolve(process.argv[2] || resolve(here, "zmbv-pcm.avi"));

const args = [
  "-y", "-hide_banner", "-loglevel", "error",
  "-f", "lavfi", "-i", "smptebars=size=320x240:rate=10:duration=4",
  "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=4",
  "-c:v", "zmbv", "-pix_fmt", "bgr0",
  "-c:a", "pcm_s16le", "-ac", "2", "-shortest",
  out,
];
const r = spawnSync("ffmpeg", args, { stdio: "inherit" });
if (r.error) throw r.error;
if (r.status !== 0) process.exit(r.status ?? 1);
console.log(`wrote ${out}`);
