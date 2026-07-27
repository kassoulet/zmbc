/**
 * End-to-end test: encode AVI → store in IndexedDB → retrieve via storage API.
 *
 * Builds a minimal AVI fixture in TypeScript, encodes it to .zmbc using the
 * real wasm encoder (same pattern as encode.test.ts), then stores the result
 * via `addVideo()` and verifies retrieval through `listVideos()`, `getVideo()`,
 * and `getVideoUrl()`.
 *
 */

import { describe, it, expect, beforeEach } from "vitest";
import { readFileSync } from "fs";
import { fileURLToPath } from "url";
import "fake-indexeddb/auto";

import {
  addVideo,
  removeVideo,
  listVideos,
  getVideo,
  getVideoBlob,
  getVideoUrl,
  StoredVideo,
} from "../src/storage";
import {
  buildMinimalAvi,
  buildMultiFrameAvi,
  buildAviWithAudio,
} from "./_avi-fixtures";

// ── Wasm module load (dev build, same as encode.test.ts) ────────────────

const wasmPath = fileURLToPath(
  new URL("../pkg-encoder-dev/zmbc_web_encoder_bg.wasm", import.meta.url),
);
const wasmModule = new WebAssembly.Module(readFileSync(wasmPath));

// ── crypto.randomUUID() polyfill ────────────────────────────────────────

if (!globalThis.crypto?.randomUUID) {
  let _counter = 0;
  (globalThis as any).crypto = {
    randomUUID: () => {
      const hex = (_counter++).toString(16).padStart(12, "0");
      return `00000000-0000-4000-8000-${hex}`;
    },
  };
}

// ═══════════════════════════════════════════════════════════════════════
function makeTestVideo(overrides: Partial<StoredVideo> = {}): Omit<StoredVideo, "id" | "addedAt"> {
  return {
    title: overrides.title ?? "Encoded Capture",
    description: overrides.description ?? "",
    tags: overrides.tags ?? [],
    zmbcBlob: overrides.zmbcBlob ?? new Blob(["dummy"], { type: "application/octet-stream" }),
    thumbnailBlob: overrides.thumbnailBlob ?? null,
    thumbnailMime: overrides.thumbnailMime ?? "",
    fileSize: overrides.fileSize ?? 100,
    width: overrides.width ?? 4,
    height: overrides.height ?? 1,
    frameCount: overrides.frameCount ?? 1,
    framerateNum: overrides.framerateNum ?? 60,
    framerateDen: overrides.framerateDen ?? 1,
    pixelFormat: overrides.pixelFormat ?? 0x08,
    compression: overrides.compression ?? 1,
    audioCodec: overrides.audioCodec ?? 0,
  };
}

// ── Database cleanup ─────────────────────────────────────────────────────

beforeEach(async () => {
  const all = await listVideos();
  await Promise.all(all.map((v) => removeVideo(v.id)));
});

// ═══════════════════════════════════════════════════════════════════════
describe("encode → save → retrieve E2E", () => {

  // ── Core flow: encode single-frame AVI, store, verify ──────────────

  it("encodes a single-frame AVI, stores via addVideo, lists it", async () => {
    const { default: init, probe_avi_details, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const aviBytes = buildMinimalAvi();
    const meta = probe_avi_details(aviBytes);
    expect(meta).not.toBeUndefined();
    expect(meta!.is_zmbv).toBe(true);

    // Encode to .zmbc
    const zmbc = encode_avi(aviBytes, 1 /* zstd */, 19, 1 /* gop_size */);
    expect(zmbc.length).toBeGreaterThan(40);
    expect(new TextDecoder().decode(zmbc.slice(0, 4))).toBe("ZMBC");

    // Store via addVideo (mirrors encode.ts saveToCollection)
    const stored = await addVideo(makeTestVideo({
      title: "Single Frame",
      tags: ["test", "pal8"],
      zmbcBlob: new Blob([zmbc], { type: "application/octet-stream" }),
      fileSize: zmbc.length,
      width: meta!.width,
      height: meta!.height,
      frameCount: meta!.frame_count,
      framerateNum: meta!.fps_num,
      framerateDen: meta!.fps_den,
      pixelFormat: 0x08, // Pal8
      compression: 1,    // Zstd
      audioCodec: meta!.has_audio ? 1 : 0,
    }));

    expect(stored.id).toBeTypeOf("string");
    expect(stored.title).toBe("Single Frame");

    meta!.free();

    // Verify listVideos returns the entry
    const list = await listVideos();
    expect(list).toHaveLength(1);
    expect(list[0].id).toBe(stored.id);
    expect(list[0].title).toBe("Single Frame");
    expect(list[0].tags).toEqual(["test", "pal8"]);
    expect(list[0].width).toBe(4);
    expect(list[0].height).toBe(1);
    expect(list[0].frameCount).toBe(1);
    expect(list[0].framerateNum).toBe(60);
    expect(list[0].framerateDen).toBe(1);
    expect(list[0].pixelFormat).toBe(0x08);
    expect(list[0].compression).toBe(1);
    expect(list[0].audioCodec).toBe(0);
    expect(list[0].fileSize).toBe(zmbc.length);
  });

  // ── Blob integrity: round-trip the encoded bytes ───────────────────

  it("preserves encoded bytes through addVideo → getVideo round-trip", async () => {
    const { default: init, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const aviBytes = buildMinimalAvi();
    const zmbc = encode_avi(aviBytes, 1, 19, 1);

    const blob = new Blob([zmbc], { type: "application/octet-stream" });
    const stored = await addVideo(makeTestVideo({
      title: "Byte Integrity",
      zmbcBlob: blob,
      fileSize: zmbc.length,
      frameCount: 1,
    }));

    const retrieved = await getVideo(stored.id);
    expect(retrieved).toBeDefined();
    expect(retrieved!.zmbcBlob).toBeInstanceOf(Blob);

    // Verify the blob content matches the original encoded bytes.
    const retrievedBytes = new Uint8Array(await retrieved!.zmbcBlob.arrayBuffer());
    expect(retrievedBytes.length).toBe(zmbc.length);
    expect(retrievedBytes).toEqual(zmbc);
  });

  // ── getVideoBlob returns the correct blob ──────────────────────────

  it("getVideoBlob returns the encoded .zmbc blob", async () => {
    const { default: init, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const aviBytes = buildMinimalAvi();
    const zmbc = encode_avi(aviBytes, 1, 19, 1);

    const blob = new Blob([zmbc], { type: "application/octet-stream" });
    const stored = await addVideo(makeTestVideo({
      title: "Blob Test",
      zmbcBlob: blob,
      fileSize: zmbc.length,
      frameCount: 1,
    }));

    const retrievedBlob = await getVideoBlob(stored.id);
    expect(retrievedBlob).toBeDefined();

    const retrievedBytes = new Uint8Array(await retrievedBlob!.arrayBuffer());
    expect(retrievedBytes).toEqual(zmbc);
  });

  // ── getVideoUrl creates a fetchable blob URL ───────────────────────

  it("getVideoUrl returns a blob: URL that fetches the full .zmbc", async () => {
    const { default: init, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const aviBytes = buildMinimalAvi();
    const zmbc = encode_avi(aviBytes, 1, 19, 1);

    const blob = new Blob([zmbc], { type: "application/octet-stream" });
    const stored = await addVideo(makeTestVideo({
      title: "URL Test",
      zmbcBlob: blob,
      fileSize: zmbc.length,
      frameCount: 1,
    }));

    const url = await getVideoUrl(stored.id);
    expect(url).toBeDefined();
    expect(url).toMatch(/^blob:/);

    const resp = await fetch(url!);
    expect(resp.ok).toBe(true);
    const fetchedBytes = new Uint8Array(await resp.arrayBuffer());
    expect(fetchedBytes.length).toBe(zmbc.length);
    expect(fetchedBytes).toEqual(zmbc);

    URL.revokeObjectURL(url!);
  });

  // ── Adding multiple encoded videos ─────────────────────────────────

  it("stores and lists multiple encoded videos", async () => {
    const { default: init, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    // Encode the same AVI but with different titles to test multiple entries.
    const aviBytes = buildMinimalAvi();
    const zmbc = encode_avi(aviBytes, 1, 19, 1);

    const titles = ["Video A", "Video B", "Video C"];
    const ids: string[] = [];

    for (const title of titles) {
      const blob = new Blob([zmbc], { type: "application/octet-stream" });
      const stored = await addVideo(makeTestVideo({
        title,
        zmbcBlob: blob,
        fileSize: zmbc.length,
        frameCount: 1,
      }));
      ids.push(stored.id);
    }

    // All three should be in listVideos
    const list = await listVideos();
    expect(list).toHaveLength(3);
    const foundTitles = list.map((v) => v.title).sort();
    expect(foundTitles).toEqual(titles);

    // Each ID should be retrievable individually with its own blob URL.
    for (const id of ids) {
      const v = await getVideo(id);
      expect(v).toBeDefined();
      expect(v!.fileSize).toBe(zmbc.length);

      const url = await getVideoUrl(id);
      expect(url).toMatch(/^blob:/);

      const resp = await fetch(url!);
      expect(await resp.blob().then((b) => b.size)).toBe(zmbc.length);

      URL.revokeObjectURL(url!);
    }
  });

  // ── Metadata from probe_avi_details flows into storage ─────────────

  it("stores accurate metadata from probe_avi_details", async () => {
    const { default: init, probe_avi_details, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const aviBytes = buildMinimalAvi();
    const meta = probe_avi_details(aviBytes);
    const zmbc = encode_avi(aviBytes, 1, 19, 1);

    const stored = await addVideo(makeTestVideo({
      title: "Metadata Test",
      zmbcBlob: new Blob([zmbc], { type: "application/octet-stream" }),
      fileSize: zmbc.length,
      width: meta!.width,         // 4
      height: meta!.height,        // 1
      frameCount: meta!.frame_count, // 1
      framerateNum: meta!.fps_num,   // 60
      framerateDen: meta!.fps_den,   // 1
      pixelFormat: 0x08,
      compression: 1,
      audioCodec: 0,
    }));

    meta!.free();

    const summary = (await listVideos())[0];
    expect(summary.width).toBe(4);
    expect(summary.height).toBe(1);
    expect(summary.frameCount).toBe(1);
    expect(summary.framerateNum).toBe(60);
    expect(summary.framerateDen).toBe(1);
    expect(summary.audioCodec).toBe(0); // no audio

    // Also verify the full entry
    const full = await getVideo(stored.id);
    expect(full!.width).toBe(4);
    expect(full!.height).toBe(1);
    expect(full!.frameCount).toBe(1);
  });

  // ── Audio metadata from AVI with PCM audio stream ──────────────────

  it("stores and retrieves audio metadata from AVI with PCM audio", async () => {
    const { default: init, probe_avi_details, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const aviBytes = buildAviWithAudio();
    const meta = probe_avi_details(aviBytes);
    expect(meta!.has_audio).toBe(true);
    expect(meta!.audio_channels).toBe(2);
    expect(meta!.audio_sample_rate).toBe(44100);
    expect(meta!.audio_bits_per_sample).toBe(16);

    const zmbc = encode_avi(aviBytes, 1, 19, 1);

    const stored = await addVideo(makeTestVideo({
      title: "Audio Capture",
      zmbcBlob: new Blob([zmbc], { type: "application/octet-stream" }),
      fileSize: zmbc.length,
      width: meta!.width,
      height: meta!.height,
      frameCount: meta!.frame_count,
      framerateNum: meta!.fps_num,
      framerateDen: meta!.fps_den,
      pixelFormat: 0x08,
      compression: 1,
      audioCodec: 1, // FLAC (encoder encodes PCM → FLAC)
    }));

    meta!.free();

    const summary = (await listVideos())[0];
    expect(summary.audioCodec).toBe(1);
    expect(summary.title).toBe("Audio Capture");
  });

  // ── Multi-frame AVI with multiple GOPs ─────────────────────────────

  it("handles a multi-frame (multi-GOP) AVI encode → store → retrieve", async () => {
    const { default: init, probe_avi_details, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    // 10 frames, GOP size 1 = 10 GOPs.
    const aviBytes = buildMultiFrameAvi(10);
    const meta = probe_avi_details(aviBytes);
    expect(meta!.frame_count).toBe(10);

    const zmbc = encode_avi(aviBytes, 1, 19, 1);
    expect(zmbc.length).toBeGreaterThan(40);

    const stored = await addVideo(makeTestVideo({
      title: "Multi-Frame (10)",
      zmbcBlob: new Blob([zmbc], { type: "application/octet-stream" }),
      fileSize: zmbc.length,
      width: meta!.width,
      height: meta!.height,
      frameCount: meta!.frame_count,
      framerateNum: meta!.fps_num,
      framerateDen: meta!.fps_den,
      pixelFormat: 0x08,
      compression: 1,
      audioCodec: 0,
    }));

    meta!.free();

    expect(stored.frameCount).toBe(10);

    const retrieved = await getVideo(stored.id);
    expect(retrieved!.frameCount).toBe(10);

    // Blob integrity for multi-GOP.
    const retrievedBytes = new Uint8Array(await retrieved!.zmbcBlob.arrayBuffer());
    expect(retrievedBytes).toEqual(zmbc);
  });

  // ── Deletion after encoding + storage ──────────────────────────────

  it("can remove a stored encoded video", async () => {
    const { default: init, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const zmbc = encode_avi(buildMinimalAvi(), 1, 19, 1);

    const stored = await addVideo(makeTestVideo({
      title: "To Delete",
      zmbcBlob: new Blob([zmbc], { type: "application/octet-stream" }),
      fileSize: zmbc.length,
    }));

    expect(await listVideos()).toHaveLength(1);

    await removeVideo(stored.id);
    expect(await listVideos()).toHaveLength(0);
    expect(await getVideo(stored.id)).toBeUndefined();
  });

  // ── Different compression modes ────────────────────────────────────

  it("stores correctly for both zlib and zstd compression modes", async () => {
    const { default: init, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const aviBytes = buildMinimalAvi();

    // Zlib (mode 0)
    const zmbcZlib = encode_avi(aviBytes, 0, 6, 1);
    const storedZlib = await addVideo(makeTestVideo({
      title: "Zlib Compressed",
      zmbcBlob: new Blob([zmbcZlib], { type: "application/octet-stream" }),
      fileSize: zmbcZlib.length,
      compression: 0,
    }));

    // Zstd (mode 1)
    const zmbcZstd = encode_avi(aviBytes, 1, 19, 1);
    const storedZstd = await addVideo(makeTestVideo({
      title: "Zstd Compressed",
      zmbcBlob: new Blob([zmbcZstd], { type: "application/octet-stream" }),
      fileSize: zmbcZstd.length,
      compression: 1,
    }));

    const list = await listVideos();
    expect(list).toHaveLength(2);

    const zlibEntry = list.find((v) => v.title === "Zlib Compressed")!;
    const zstdEntry = list.find((v) => v.title === "Zstd Compressed")!;
    expect(zlibEntry.compression).toBe(0);
    expect(zstdEntry.compression).toBe(1);

    // Both should produce valid (different) .zmbc output.
    const zlibBytes = new Uint8Array(await (await getVideoBlob(storedZlib.id))!.arrayBuffer());
    const zstdBytes = new Uint8Array(await (await getVideoBlob(storedZstd.id))!.arrayBuffer());
    expect(new TextDecoder().decode(zlibBytes.slice(0, 4))).toBe("ZMBC");
    expect(new TextDecoder().decode(zstdBytes.slice(0, 4))).toBe("ZMBC");
    // Different compression modes produce different output.
    expect(zlibBytes).not.toEqual(zstdBytes);
  });

  // ── Verify fileSize matches actual blob size ───────────────────────

  it("fileSize matches the actual .zmbc blob size", async () => {
    const { default: init, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const aviBytes = buildMinimalAvi();
    const zmbc = encode_avi(aviBytes, 1, 19, 1);

    const stored = await addVideo(makeTestVideo({
      title: "Size Check",
      zmbcBlob: new Blob([zmbc], { type: "application/octet-stream" }),
      fileSize: zmbc.length,
    }));

    expect(stored.fileSize).toBe(zmbc.length);

    const summary = (await listVideos())[0];
    expect(summary.fileSize).toBe(zmbc.length);
  });

  // ── Unique blob URLs for sequentially stored videos ────────────────

  it("creates distinct blob URLs for distinct stored videos", async () => {
    const { default: init, encode_avi } = await import("zmbc-web-encoder");
    await init(wasmModule);

    const aviBytes = buildMinimalAvi();
    const zmbc = encode_avi(aviBytes, 1, 19, 1);

    const a = await addVideo(makeTestVideo({
      title: "First", fileSize: zmbc.length,
      zmbcBlob: new Blob([zmbc], { type: "application/octet-stream" }),
    }));
    const b = await addVideo(makeTestVideo({
      title: "Second", fileSize: zmbc.length,
      zmbcBlob: new Blob([zmbc], { type: "application/octet-stream" }),
    }));

    const urlA = await getVideoUrl(a.id);
    const urlB = await getVideoUrl(b.id);

    expect(urlA).not.toBe(urlB);

    // Both should fetch the same content (same encoded bytes).
    const bytesA = new Uint8Array(await (await fetch(urlA!)).arrayBuffer());
    const bytesB = new Uint8Array(await (await fetch(urlB!)).arrayBuffer());
    expect(bytesA).toEqual(zmbc);
    expect(bytesB).toEqual(zmbc);

    URL.revokeObjectURL(urlA!);
    URL.revokeObjectURL(urlB!);
  });
});
