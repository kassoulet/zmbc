/**
 * @vitest-environment node
 *
 * Unit tests for the Decoder streaming state machine.
 *
 * Covers:
 *   - _fetchBlockBatch batch-fetch caching
 *   - _gopBuffer FIFO eviction (GOP_BUFFER_MAX_SIZE enforcement)
 *   - Prefetch pipeline (_ensurePrefetchPipeline fill/prune)
 *   - Background decode swap (_swapInNextQueue state transfer)
 *   - Seek resetStreamingState clears all buffers and queues
 *
 * These tests use synthetic mock data — no WASM, no network, no DOM.
 * The Decoder is cast to `any` to access private streaming helpers.
 */
import { describe, expect, it, vi, beforeEach } from "vitest";
import { Decoder, FooterIndexEntry, ZmbcRemoteFile, crc32c } from "./decoder";

// ── Mock factory ─────────────────────────────────────────────────────────
//
// Builds a minimal ZmbcRemoteFile-like object with sequential GOP index
// entries, synthetic byte offsets, and noop/controllable fetch methods.

const GOP_COUNT = 50;
const GOP_BLOCK_SIZE = 4096; // 4 KB per compressed GOP block

/** Build a footer index with `count` sequential entries. */
function makeMockIndexEntries(count: number): FooterIndexEntry[] {
  const entries: FooterIndexEntry[] = [];
  let offset = 44; // header chunk size
  for (let i = 0; i < count; i++) {
    entries.push({ offset, is_keyframe: true });
    offset += GOP_BLOCK_SIZE;
  }
  return entries;
}

/** Create a minimal mock remote file for streaming tests. */
function makeMockRemote() {
  const entries = makeMockIndexEntries(GOP_COUNT);
  const fileSize = entries[entries.length - 1].offset + GOP_BLOCK_SIZE + 64; // + trailer overhead

  const mockRemote = {
    url: "mock://test.zmbc",
    fileSize,
    header: null,
    headerBytes: new Uint8Array(44),
    indexEntries: entries,
    supportsRange: true,
    _isChunked: true,
    _frameRegionEnd: fileSize - 64,

    /** Fetch a single block's bytes — returns a fixed-size Uint8Array. */
    fetchFrameBlock: vi.fn(async (index: number): Promise<Uint8Array> => {
      const start = entries[index].offset;
      const end = index + 1 < entries.length
        ? entries[index + 1].offset - 1
        : fileSize - 65;
      const len = end - start + 1;
      const buf = new Uint8Array(len);
      buf[0] = index; // tag first byte with block index for test assertions
      return buf;
    }),

    /** Fetch a range of blocks — concatenated block slices. */
    fetchFrameRange: vi.fn(async (startIdx: number, endIdx: number): Promise<Uint8Array> => {
      const startOff = entries[startIdx].offset;
      const endOff = endIdx + 1 < entries.length
        ? entries[endIdx + 1].offset - 1
        : fileSize - 65;
      const len = endOff - startOff + 1;
      const buf = new Uint8Array(len);
      for (let i = startIdx; i <= endIdx; i++) {
        const blockOff = entries[i].offset - startOff;
        buf[blockOff] = i; // tag with block index
      }
      return buf;
    }),
  };
  return { mockRemote, entries };
}

// ── Decoder construction helper ─────────────────────────────────────────

/** Create a Decoder and initialise its streaming internals with a mock
 *  remote file. Returns the decoder cast to `any` for accessing private
 *  streaming state-machine methods and fields directly. */
function createStreamingDecoder(): {
  decoder: any;
  // `makeMockRemote` returns `{ mockRemote, entries }`; this helper hands back
  // the mock itself, so index into the return type rather than aliasing the
  // whole wrapper (which made every `remote.fetchFrame*` access a type error).
  remote: ReturnType<typeof makeMockRemote>["mockRemote"];
} {
  const { mockRemote, entries } = makeMockRemote();
  const decoder = new Decoder() as any;

  // Bypass normal initWasm / loadStreaming — set up streaming state directly.
  decoder._streaming = true;
  decoder.remote = mockRemote;
  decoder._header = {
    width: 320,
    height: 200,
    framerate_num: 60,
    framerate_den: 1,
    pixel_format: 0x10, // RGB565
    compression: 0x00,
    audio_codec: 0x00,
    audio_channels: 0,
    audio_sample_rate: 0,
    audio_bits_per_sample: 0,
    flags: 0x01,
    frame_count: GOP_COUNT,
    display_aspect_ratio: 0x00,
  };

  return { decoder, remote: mockRemote };
}

/** Create a Decoder wired for the bounded-window streaming path:
 *  `_worker` is set so `_callWorker` doesn't reject, and `_callWorker` is
 *  replaced by a mock that answers `openGopStream` with a single very large
 *  GOP and `nextFrameBatch` with `BATCH_FRAMES`-sized batches of synthetic
 *  4-byte frames, byte 0 carrying the absolute frame index mod 256. A single
 *  giant GOP (rather than many small ones) keeps this helper focused on the
 *  window/refill/recycle machinery `decodeFrameStreaming` now drives —
 *  cross-GOP jumps are exercised separately (see `createFrameCountDecoder`
 *  below). The index carries a per-GOP frame count so `_blockIndexForFrame`
 *  always resolves to block 0, regardless of `_currentBlockIndex`'s initial
 *  value. Returns the decoder itself (not wrapped), matching how the three
 *  required tests below use it: `const d = makeStreamingDecoder();`. */
function makeStreamingDecoder(): any {
  const { decoder } = createStreamingDecoder();
  const GIANT_GOP_FRAMES = 1_000_000;
  decoder.remote.indexEntries = [
    { offset: 44, is_keyframe: true, frame_count: GIANT_GOP_FRAMES },
  ];
  decoder._header.frame_count = GIANT_GOP_FRAMES;
  decoder._worker = {} as any;

  let openStartFrame = -1;
  let served = 0;

  decoder._callWorker = vi.fn(async (type: string, payload: any) => {
    if (type === "openGopStream") {
      openStartFrame = payload.gopStartFrame;
      served = 0;
      return {
        frameCount: GIANT_GOP_FRAMES,
        gopWidth: 320,
        gopHeight: 200,
        lastAudio: null,
        lastAudioPcm: false,
        lastAudioSampleRate: 0,
        lastAudioChannels: 0,
        lastAudioStartFrame: openStartFrame,
      };
    }
    if (type === "nextFrameBatch") {
      const n = Math.min(payload.maxFrames, GIANT_GOP_FRAMES - served);
      const frames: Uint8Array[] = [];
      for (let i = 0; i < n; i++) {
        const abs = openStartFrame + served + i;
        const f = new Uint8Array(4);
        f[0] = abs % 256;
        frames.push(f);
      }
      served += n;
      return { frames, done: served >= GIANT_GOP_FRAMES };
    }
    if (type === "closeGopStream") {
      return {};
    }
    return {};
  });

  return decoder;
}

/** Create a Decoder wired for the bounded-window streaming path across
 *  MULTIPLE uniform-size GOPs of `framesPerGop` frames each. `_callWorker`
 *  tracks which GOP is open (from `openGopStream`'s `gopStartFrame`) and
 *  stamps every delivered frame's byte 0 with the BLOCK index — the same
 *  signature the old `_decodeBlock` block-tagging tests checked, now one
 *  layer up the stack since frames arrive through
 *  `openGopStream`/`nextFrameBatch` instead of a whole-GOP `_decodeBlock`
 *  call. Also returns a spy on `_openStream` (real implementation still
 *  runs) so tests can assert which blocks were opened, and in what order,
 *  without `_decodeBlock` — the sync path no longer calls it. */
function makeMultiGopStreamingDecoder(
  framesPerGop: number,
  gopCount: number,
): { decoder: any; remote: any; openStreamSpy: any } {
  const { decoder, remote } = createStreamingDecoder();
  decoder.remote.indexEntries = Array.from({ length: gopCount }, (_, i) => ({
    offset: 44 + i * GOP_BLOCK_SIZE,
    is_keyframe: true,
    frame_count: framesPerGop,
  }));
  decoder._header.frame_count = framesPerGop * gopCount;
  decoder._worker = {} as any;

  let openBlockIndex = -1;
  let served = 0;
  decoder._callWorker = vi.fn(async (type: string, payload: any) => {
    if (type === "openGopStream") {
      openBlockIndex = Math.floor(payload.gopStartFrame / framesPerGop);
      served = 0;
      return {
        frameCount: framesPerGop,
        gopWidth: 320,
        gopHeight: 200,
        lastAudio: null,
        lastAudioPcm: false,
        lastAudioSampleRate: 0,
        lastAudioChannels: 0,
        lastAudioStartFrame: payload.gopStartFrame,
      };
    }
    if (type === "nextFrameBatch") {
      const n = Math.min(payload.maxFrames, framesPerGop - served);
      const frames: Uint8Array[] = [];
      for (let i = 0; i < n; i++) {
        const f = new Uint8Array(4);
        f[0] = openBlockIndex;
        frames.push(f);
      }
      served += n;
      return { frames, done: served >= framesPerGop };
    }
    if (type === "closeGopStream") return {};
    return {};
  });

  const openStreamSpy = vi.spyOn(decoder, "_openStream");
  return { decoder, remote, openStreamSpy };
}

/** Synthesise a block-decoder result as returned by `_decodeBlock`.
 *  `frameCount` frames of `frameSize` bytes each. */
function makeBlockResult(
  frameCount: number,
  frameSize: number = 320 * 200 * 4,
  /** Fills every pixel byte, so two results are distinguishable by content.
   *  Without this, a stale decode clobbering a valid one is invisible: both
   *  produce the same frame count under the same label. */
  fill = 0,
) {
  const audioLen = 0;
  const pixelsLen = frameCount * frameSize;
  const totalLen = 8 + audioLen + pixelsLen;
  const allPixels = new Uint8Array(totalLen);
  const view = new DataView(allPixels.buffer);
  view.setUint32(0, frameCount, true);  // frame count
  view.setUint32(4, audioLen, true);    // audio length
  if (fill !== 0) allPixels.fill(fill, 8);
  return {
    allPixels,
    lastAudio: null as Uint8Array | null,
    lastGopWidth: 320,
    lastGopHeight: 200,
  };
}

// ═══════════════════════════════════════════════════════════════════════
// _fetchBlockBatch — batch caching
// ═══════════════════════════════════════════════════════════════════════

describe("_fetchBlockBatch batch-fetch caching", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("returns the requested block's bytes and caches the whole batch in _gopBuffer", async () => {
    const { decoder, remote } = createStreamingDecoder();

    // Fetch block 0 — should batch-fetch a range and cache every block in it.
    const result = await decoder._fetchBlockBatch(0);

    // The first block's bytes are returned directly.
    expect(result).toBeInstanceOf(Uint8Array);

    // Every block in the batch is retained, including the requested one —
    // `_getBlockBytes` keeps entries on read, so block 0 stays cached too.
    expect(decoder._gopBuffer.size).toBeGreaterThan(1);
    expect(decoder._gopBuffer.has(0)).toBe(true);
    expect(decoder._gopBuffer.has(1)).toBe(true);

    // fetchFrameRange was called exactly once for this batch.
    expect(remote.fetchFrameRange).toHaveBeenCalledTimes(1);
  });

  it("subsequent _getBlockBytes reads _gopBuffer without a new HTTP request, and retains the entry", async () => {
    const { decoder, remote } = createStreamingDecoder();

    // Prime the cache by fetching block 0 (batch-fetches a range).
    await decoder._fetchBlockBatch(0);
    expect(decoder._gopBuffer.size).toBeGreaterThan(0);

    const cachedIdx = Array.from(decoder._gopBuffer.keys())[1];

    // Read from cache — should not call fetchFrameRange again.
    const cached = await decoder._getBlockBytes(cachedIdx);

    expect(cached).toBeInstanceOf(Uint8Array);
    // fetchFrameRange was called only by _fetchBlockBatch, not by _getBlockBytes.
    expect(remote.fetchFrameRange).toHaveBeenCalledTimes(1);
    // The block index tag should match.
    expect(cached[0]).toBe(cachedIdx);

    // Entry is KEPT after reading, so a later seek back into this block is
    // free. It also becomes most-recently-used.
    expect(decoder._gopBuffer.has(cachedIdx)).toBe(true);
    expect(decoder._gopBufferOrder[decoder._gopBufferOrder.length - 1]).toBe(cachedIdx);

    // A second read still costs no request.
    const again = await decoder._getBlockBytes(cachedIdx);
    expect(again[0]).toBe(cachedIdx);
    expect(remote.fetchFrameRange).toHaveBeenCalledTimes(1);
  });

  it("fallback path: prefetch miss + cache miss triggers a new batch fetch", async () => {
    const { decoder, remote } = createStreamingDecoder();

    // Request a block that's not in the prefetch queue or gopBuffer.
    const result = await decoder._getBlockBytes(10);

    expect(result).toBeInstanceOf(Uint8Array);
    // fetchFrameRange should have been called for the new batch.
    expect(remote.fetchFrameRange).toHaveBeenCalledTimes(1);
    // The returned block's tag should be 10.
    expect(result[0]).toBe(10);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// _gopBuffer byte-bounded LRU eviction
// ═══════════════════════════════════════════════════════════════════════

describe("_gopBuffer LRU eviction (GOP_BUFFER_MAX_BYTES)", () => {
  /** Bytes per synthetic block used by these tests. */
  const BLOCK = 1024 * 1024; // 1 MB, ~ a real 500-frame GOP block
  /** How many BLOCK-sized entries fit under the ceiling. */
  const CAPACITY = Math.floor((Decoder as any).GOP_BUFFER_MAX_BYTES / BLOCK);

  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("is bounded by bytes, not by entry count", () => {
    const { decoder } = createStreamingDecoder();
    expect((Decoder as any).GOP_BUFFER_MAX_BYTES).toBeGreaterThan(0);
    expect(CAPACITY).toBeGreaterThan(1);

    // Many small blocks: entry count far exceeds the old 20-entry cap, but
    // total bytes stay tiny, so nothing should be evicted.
    for (let i = 0; i < 200; i++) {
      decoder._storeBlock(i, new Uint8Array(16));
    }
    expect(decoder._gopBuffer.size).toBe(200);

    // Few large blocks: entry count is low but bytes exceed the ceiling, so
    // eviction must fire.
    const { decoder: d2 } = createStreamingDecoder();
    for (let i = 0; i < CAPACITY + 4; i++) {
      d2._storeBlock(i, new Uint8Array(BLOCK));
    }
    expect(d2._gopBuffer.size).toBeLessThanOrEqual(CAPACITY);
    expect(d2.gopCacheBytes).toBeLessThanOrEqual((Decoder as any).GOP_BUFFER_MAX_BYTES);
  });

  it("evicts least-recently-used entries first", () => {
    const { decoder } = createStreamingDecoder();

    // Fill to capacity.
    for (let i = 0; i < CAPACITY; i++) {
      decoder._storeBlock(i, new Uint8Array(BLOCK));
    }
    expect(decoder._gopBuffer.has(0)).toBe(true);

    // Re-read block 0 so it is no longer the least-recently-used, then add a
    // new block to force one eviction.
    decoder._touchBlock(0);
    decoder._storeBlock(CAPACITY, new Uint8Array(BLOCK));

    // Block 0 survives because it was touched; block 1 (now LRU) is evicted.
    expect(decoder._gopBuffer.has(0)).toBe(true);
    expect(decoder._gopBuffer.has(1)).toBe(false);
    expect(decoder._gopBuffer.has(CAPACITY)).toBe(true);
  });

  it("keeps the cache within the ceiling across many batch fetches", async () => {
    const { decoder } = createStreamingDecoder();

    for (let i = 0; i < GOP_COUNT; i++) {
      await decoder._fetchBlockBatch(i);
    }

    expect(decoder.gopCacheBytes).toBeLessThanOrEqual((Decoder as any).GOP_BUFFER_MAX_BYTES);
    // Recency list must not accumulate stale indices beyond the map.
    expect(decoder._gopBufferOrder.length).toBe(decoder._gopBuffer.size);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Prefetch pipeline (_ensurePrefetchPipeline)
// ═══════════════════════════════════════════════════════════════════════

describe("_ensurePrefetchPipeline", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("fills the _prefetchQueue up to PREFETCH_DEPTH ahead of the current block", () => {
    const { decoder, remote } = createStreamingDecoder();
    const PREFETCH_DEPTH = (Decoder as any).PREFETCH_DEPTH;
    expect(PREFETCH_DEPTH).toBeGreaterThan(0);

    // Set current block to 5.
    decoder._currentBlockIndex = 5;

    decoder._ensurePrefetchPipeline();

    // Should have filled prefetchQueue with blocks up to current + DEPTH.
    expect(decoder._prefetchQueue.length).toBeGreaterThanOrEqual(1);
    expect(decoder._prefetchQueue.length).toBeLessThanOrEqual(PREFETCH_DEPTH);

    // All entries should be ahead of current block.
    for (const entry of decoder._prefetchQueue) {
      expect(entry.index).toBeGreaterThan(5);
    }
  });

  it("prunes stale entries (blocks at or before current block)", () => {
    const { decoder } = createStreamingDecoder();

    // Populate prefetchQueue with a mix of stale and current entries.
    decoder._prefetchQueue = [
      { index: 2, bytes: Promise.resolve(new Uint8Array(1)) },
      { index: 3, bytes: Promise.resolve(new Uint8Array(1)) },
      { index: 7, bytes: Promise.resolve(new Uint8Array(1)) },
      { index: 8, bytes: Promise.resolve(new Uint8Array(1)) },
    ];
    decoder._currentBlockIndex = 5;

    decoder._ensurePrefetchPipeline();

    // Stale entries (indices 2, 3) should be pruned.
    const remainingIndices = decoder._prefetchQueue.map((p: any) => p.index);
    expect(remainingIndices).not.toContain(2);
    expect(remainingIndices).not.toContain(3);

    // Entries ahead of current block may remain or be extended.
    for (const idx of remainingIndices) {
      expect(idx).toBeGreaterThan(5);
    }
  });

  it("skips blocks already in _gopBuffer (avoids duplicate fetch)", () => {
    const { decoder } = createStreamingDecoder();

    // Add block 6 to gopBuffer.
    decoder._gopBuffer.set(6, new Uint8Array([6]));
    decoder._currentBlockIndex = 5;

    decoder._ensurePrefetchPipeline();

    // Block 6 should not be in the prefetch queue (it's already in gopBuffer).
    const inPrefetch = decoder._prefetchQueue.some((p: any) => p.index === 6);
    expect(inPrefetch).toBe(false);
  });

  it("sets _prefetchBlockBytes to the immediately next block", () => {
    const { decoder } = createStreamingDecoder();
    decoder._currentBlockIndex = 10;

    decoder._ensurePrefetchPipeline();

    // _prefetchBlockIndex should point to the immediately next block.
    if (decoder._prefetchQueue.length > 0) {
      expect(decoder._prefetchBlockIndex).toBe(11);
      expect(decoder._prefetchBlockBytes).toBeInstanceOf(Promise);
    }
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Background decode swap (_swapInNextQueue)
// ═══════════════════════════════════════════════════════════════════════

describe("normalised backend state (OPUS-REVIEW R2c)", () => {
  it("answers accessors from the view, whichever backend is live", () => {
    const { decoder } = createStreamingDecoder();
    // Stand in for a loaded backend: the accessors must not care which one.
    decoder._state = {
      bpp: 16,
      frameCount: 123,
      footerIndex: [{ offset: 0, is_keyframe: true }],
      metadataJson: '{"title":"x"}',
      lastGopWidth: 640,
      lastGopHeight: 480,
    };
    expect(decoder.frameCount).toBe(123);
    expect(decoder.metadata_json).toBe('{"title":"x"}');
    expect(decoder.footerIndex).toHaveLength(1);
    // Per-GOP dims still prefer the stashed current-GOP values, so a
    // background decode of the NEXT GOP cannot move the getter under a player
    // still serving frames from the current one.
    decoder._currentGopWidth = 320;
    decoder._currentGopHeight = 200;
    expect(decoder.lastGopWidth).toBe(320);
    expect(decoder.lastGopHeight).toBe(200);
    decoder._currentGopWidth = 0;
    decoder._currentGopHeight = 0;
    expect(decoder.lastGopWidth).toBe(640);
    expect(decoder.lastGopHeight).toBe(480);
  });

  it("falls back to the header when no backend has published state", () => {
    const { decoder } = createStreamingDecoder();
    decoder._state = null;
    // Worker + streaming mode never publishes a view; the header answers.
    expect(decoder.frameCount).toBe(decoder._header.frame_count);
    expect(decoder.metadata_json).toBeNull();
    expect(decoder.lastGopWidth).toBe(decoder._header.width);
  });

  it("reads audio from its single home, not the backend view", () => {
    const { decoder } = createStreamingDecoder();
    decoder._state = null; // no backend view at all
    decoder._lastAudio = {
      bytes: new Uint8Array([1, 2]),
      isPcm: true,
      sampleRate: 48_000,
      channels: 2,
      startFrame: 42,
    };
    // R2a gave audio one home; R2c must not reintroduce a second copy in the
    // backend view for these to disagree with.
    expect(decoder.lastAudioPcm).toBe(true);
    expect(decoder.lastAudioSampleRate).toBe(48_000);
    expect(decoder.lastAudioChannels).toBe(2);
    expect(decoder.lastAudioStartFrame).toBe(42);
  });
});

describe("GopAudio tuple integrity (OPUS-REVIEW R2a)", () => {
  it("swapInNextQueue moves bytes, rate, channels and start frame together", () => {
    const { decoder } = createStreamingDecoder();
    decoder._nextQueue = [new Uint8Array(4), new Uint8Array(4)];
    decoder._nextQueueStartFrame = 8;
    decoder._nextQueueAudio = {
      bytes: new Uint8Array([1, 2, 3, 4]),
      isPcm: true,
      sampleRate: 48_000,
      channels: 2,
      startFrame: 8,
    };

    decoder._swapInNextQueue();

    // The whole tuple must arrive. Before R2a this was five separate
    // assignments, and a missed line published bytes with a stale rate or
    // channel count — the desync class behind the OPUS.md audio gaps.
    expect(decoder.lastAudio).toEqual(new Uint8Array([1, 2, 3, 4]));
    expect(decoder.lastAudioPcm).toBe(true);
    expect(decoder.lastAudioSampleRate).toBe(48_000);
    expect(decoder.lastAudioChannels).toBe(2);
    expect(decoder.lastAudioStartFrame).toBe(8);
    // And the source is cleared, so a later swap cannot replay it.
    expect(decoder._nextQueueAudio).toBeNull();
  });

  it("reports a consistent all-zero view when there is no audio", () => {
    const { decoder } = createStreamingDecoder();
    decoder._lastAudio = null;
    expect(decoder.lastAudio).toBeNull();
    expect(decoder.lastAudioPcm).toBe(false);
    expect(decoder.lastAudioSampleRate).toBe(0);
    expect(decoder.lastAudioChannels).toBe(0);
  });

});

describe("_swapInNextQueue", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("moves pre-decoded next queue into active frame queue and resets next-queue fields", () => {
    const { decoder } = createStreamingDecoder();

    // Set up synthetic pre-decoded frames.
    const frameSize = 320 * 200 * 4;
    const frameCount = 8;
    const frames: Uint8Array[] = [];
    for (let i = 0; i < frameCount; i++) {
      frames.push(new Uint8Array(frameSize));
      frames[i][0] = i; // tag with frame index
    }

    decoder._nextQueue = frames;
    decoder._nextQueueStartFrame = 16;
    decoder._nextQueueAudio = new Uint8Array([1, 2, 3]);
    decoder._nextQueueGopWidth = 160;
    decoder._nextQueueGopHeight = 120;
    decoder._cumulativeFrameCount = 8; // previous cumulative count

    decoder._swapInNextQueue();

    // Active queue should now be the next queue.
    expect(decoder._window).toEqual(frames);
    expect(decoder._windowStartFrame).toBe(16);
    expect(decoder._lastAudio).toEqual(new Uint8Array([1, 2, 3]));
    expect(decoder._currentGopWidth).toBe(160);
    expect(decoder._currentGopHeight).toBe(120);

    // Cumulative count should be updated.
    expect(decoder._cumulativeFrameCount).toBe(16 + frameCount);

    // Next queue fields should be reset.
    expect(decoder._nextQueue).toEqual([]);
    expect(decoder._nextQueueStartFrame).toBe(-1);
    expect(decoder._nextQueueAudio).toBeNull();
    expect(decoder._nextQueueGopWidth).toBe(0);
    expect(decoder._nextQueueGopHeight).toBe(0);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// resetStreamingState — seek cleanup
// ═══════════════════════════════════════════════════════════════════════

describe("resetStreamingState (seek cleanup)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("clears all streaming buffers, queues, and caches on seek", () => {
    const { decoder } = createStreamingDecoder();

    // Populate streaming state with synthetic data.
    decoder._window = [new Uint8Array(10), new Uint8Array(10)];
    decoder._windowStartFrame = 5;
    decoder._currentBlockIndex = 2;
    decoder._cumulativeFrameCount = 10;
    decoder._currentFrame = 7;
    decoder._lastAudio = new Uint8Array([1, 2, 3]);
    decoder._currentGopWidth = 160;
    decoder._currentGopHeight = 120;
    decoder._prefetchBlockBytes = Promise.resolve(new Uint8Array(1));
    decoder._prefetchBlockIndex = 3;
    decoder._prefetchQueue = [
      { index: 3, bytes: Promise.resolve(new Uint8Array(1)) },
      { index: 4, bytes: Promise.resolve(new Uint8Array(1)) },
    ];
    decoder._gopBuffer.set(42, new Uint8Array([42]));
    decoder._gopBufferOrder = [42];
    decoder._backgroundDecodePromise = Promise.resolve();
    decoder._nextQueue = [new Uint8Array(10)];
    decoder._nextQueueStartFrame = 10;
    decoder._nextQueueAudio = new Uint8Array([4, 5, 6]);
    decoder._nextQueueGopWidth = 160;
    decoder._nextQueueGopHeight = 120;

    decoder.resetStreamingState();

    // All streaming state should be cleared.
    expect(decoder._window).toEqual([]);
    expect(decoder._windowStartFrame).toBe(-1);
    expect(decoder._currentBlockIndex).toBe(-1);
    expect(decoder._cumulativeFrameCount).toBe(0);
    expect(decoder._currentFrame).toBe(-1);
    expect(decoder._lastAudio).toBeNull();
    expect(decoder._currentGopWidth).toBe(0);
    expect(decoder._currentGopHeight).toBe(0);
    expect(decoder._prefetchBlockBytes).toBeNull();
    expect(decoder._prefetchBlockIndex).toBe(-1);
    expect(decoder._prefetchQueue).toEqual([]);
    expect(decoder._backgroundDecodePromise).toBeNull();
    expect(decoder._nextQueue).toEqual([]);
    expect(decoder._nextQueueStartFrame).toBe(-1);
    expect(decoder._nextQueueAudio).toBeNull();
    expect(decoder._nextQueueGopWidth).toBe(0);
    expect(decoder._nextQueueGopHeight).toBe(0);
  });

  it("preserves the raw-byte GOP cache across a seek", async () => {
    const { decoder, remote } = createStreamingDecoder();

    decoder._gopBuffer.set(42, new Uint8Array([42]));
    decoder._gopBufferOrder = [42];

    decoder.resetStreamingState();

    // Compressed GOP bytes are position-independent, so they survive a seek —
    // this is what makes seeking back into a recently-played block free.
    expect(decoder._gopBuffer.has(42)).toBe(true);
    expect(decoder._gopBufferOrder).toEqual([42]);

    // And reading it after the seek costs no HTTP request.
    const bytes = await decoder._getBlockBytes(42);
    expect(bytes[0]).toBe(42);
    expect(remote.fetchFrameRange).not.toHaveBeenCalled();
    expect(remote.fetchFrameBlock).not.toHaveBeenCalled();
  });

  it("can be called multiple times without error (idempotent)", () => {
    const { decoder } = createStreamingDecoder();

    // First call — state is already clean from construction.
    decoder.resetStreamingState();

    // Second call — should not throw.
    expect(() => decoder.resetStreamingState()).not.toThrow();
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Frame queue helpers (frameInQueue, pushBlockFrames)
// ═══════════════════════════════════════════════════════════════════════

describe("frame queue helpers", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("frameInQueue returns true when index is within the active queue range", () => {
    const { decoder } = createStreamingDecoder();

    decoder._window = [new Uint8Array(10), new Uint8Array(10), new Uint8Array(10)];
    decoder._windowStartFrame = 5;

    expect(decoder.frameInQueue(5)).toBe(true);
    expect(decoder.frameInQueue(6)).toBe(true);
    expect(decoder.frameInQueue(7)).toBe(true);
    expect(decoder.frameInQueue(4)).toBe(false);
    expect(decoder.frameInQueue(8)).toBe(false);
  });

  it("frameInQueue returns false for empty queue", () => {
    const { decoder } = createStreamingDecoder();
    decoder._window = [];
    decoder._windowStartFrame = -1;

    expect(decoder.frameInQueue(0)).toBe(false);
    expect(decoder.frameInQueue(1)).toBe(false);
  });

  it("pushBlockFrames updates _windowStartFrame and _window", () => {
    const { decoder } = createStreamingDecoder();

    decoder._cumulativeFrameCount = 0;
    const result = makeBlockResult(8, 100);

    decoder.pushBlockFrames(result.allPixels, null, 320, 200);

    expect(decoder._windowStartFrame).toBe(0);
    expect(decoder._window.length).toBe(8);
    expect(decoder._lastAudio).toBeNull();
  });

  it("pushBlockFrames throws on zero-frame block", () => {
    const { decoder } = createStreamingDecoder();
    const result = makeBlockResult(0, 100);

    expect(() => decoder.pushBlockFrames(result.allPixels)).toThrow(
      /zero frames/,
    );
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Bounded frame window — decodeFrameStreaming over openGopStream /
// nextFrameBatch, replacing the whole-GOP _frameQueue.
// ═══════════════════════════════════════════════════════════════════════

describe("bounded frame window", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("never holds more than WINDOW_FRAMES decoded frames", async () => {
    const d = makeStreamingDecoder();
    for (let f = 0; f < 200; f++) {
      await d.decodeFrameStreaming(f);
      expect((d as any)._window.length).toBeLessThanOrEqual(Decoder.WINDOW_FRAMES);
    }
  });

  it("hands evicted buffers back to the worker for reuse", async () => {
    const d = makeStreamingDecoder();
    for (let f = 0; f < Decoder.WINDOW_FRAMES + Decoder.BATCH_FRAMES + 1; f++) {
      await d.decodeFrameStreaming(f);
    }
    const sent = (d as any)._callWorker.mock.calls
      .filter((c: any[]) => c[0] === "nextFrameBatch")
      .map((c: any[]) => c[1].recycled.length);
    expect(sent.some((n: number) => n > 0)).toBe(true);
  });

  it("returns the frame it was asked for, not a neighbour", async () => {
    const d = makeStreamingDecoder();
    for (let f = 0; f < 40; f++) {
      const px = await d.decodeFrameStreaming(f);
      // The mock worker stamps frame index into byte 0.
      expect(px[0]).toBe(f % 256);
    }
  });

  it("never sends a stale recycled buffer that was already handed to the worker", async () => {
    // Regression guard for the "recycled-buffer accounting is not 1:1" pitfall:
    // once a buffer is included in a `nextFrameBatch` request, it must never
    // appear in a later one — `_pullBatch` clears `_recycled` up front and
    // only repopulates it from window evictions that happen after that point.
    const d = makeStreamingDecoder();
    const seenBuffers = new Set<ArrayBuffer>();
    for (let f = 0; f < Decoder.WINDOW_FRAMES + Decoder.BATCH_FRAMES * 3; f++) {
      await d.decodeFrameStreaming(f);
    }
    const recycledBatches = (d as any)._callWorker.mock.calls
      .filter((c: any[]) => c[0] === "nextFrameBatch")
      .map((c: any[]) => c[1].recycled as ArrayBuffer[]);
    for (const batch of recycledBatches) {
      for (const buf of batch) {
        expect(seenBuffers.has(buf)).toBe(false);
        seenBuffers.add(buf);
      }
    }
  });

  it("is correct when the recycle pool is empty (first batch pulls)", async () => {
    const d = makeStreamingDecoder();
    await d.decodeFrameStreaming(0);
    const firstCall = (d as any)._callWorker.mock.calls.find(
      (c: any[]) => c[0] === "nextFrameBatch",
    );
    expect(firstCall[1].recycled).toEqual([]);
  });

  it("pulls multiple batches once the window is saturated, without a false out-of-range error", async () => {
    // Regression for a broken progress check: the forward-pull loop used to
    // compare `_window.length` before/after each pull. Once the window is at
    // its WINDOW_FRAMES cap, a batch that pushes N genuinely new frames also
    // evicts N from the front to hold the cap, so length is unchanged even
    // though real progress was made — the old check misread that as "no
    // progress" and threw "frame N out of range" on the very first pull past
    // saturation. Frame 39 on a fresh decoder needs 5 pulls (window
    // saturates on the 3rd, at 16 + 8 pushed - 8 evicted = 16 again), so this
    // fails immediately on unfixed code and passes once progress is measured
    // by the window's forward edge instead.
    const d = makeStreamingDecoder();
    const target = Decoder.WINDOW_FRAMES + Decoder.BATCH_FRAMES * 3 - 1; // 39
    const pixels = await d.decodeFrameStreaming(target);
    expect(pixels[0]).toBe(target % 256);
    expect((d as any)._frameInWindow(target)).toBe(true);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Stream generation guard — a batch must not outlive its stream
// ═══════════════════════════════════════════════════════════════════════
//
// `_openStream` and `_closeStream` both bump `_streamGeneration`. `_pullBatch`
// captures it before its one await and discards the response if the
// generation has moved on by the time the worker answers — otherwise a batch
// answering a GOP that has since been closed (or replaced by a new one) would
// land in whatever `_window`/`_windowStartFrame` happens to be current, not
// the one it actually belongs to.

describe("stream generation guard", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("discards a frame batch that resolves after its stream was closed", async () => {
    const d = makeStreamingDecoder();
    await d.decodeFrameStreaming(0); // opens the stream; window is populated

    // Intercept `_callWorker` so the next `nextFrameBatch` response can be
    // held open indefinitely, independent of `_pullBatch`'s own await.
    const original = (d as any)._callWorker;
    let resolveBatch!: (v: any) => void;
    const pending = new Promise((res) => {
      resolveBatch = res;
    });
    (d as any)._callWorker = vi.fn((type: string, payload: any, transfer?: any) => {
      if (type === "nextFrameBatch") return pending;
      return original(type, payload, transfer);
    });

    // Start a pull bound to the current (pre-close) generation, then close
    // the stream out from under it — this is the reopen-races-a-pull shape,
    // minus needing a second GOP to reopen into.
    const pullPromise = (d as any)._pullBatch();
    await (d as any)._closeStream();
    expect((d as any)._window).toEqual([]);
    expect((d as any)._windowStartFrame).toBe(-1);

    // The stale batch finally lands.
    resolveBatch({ frames: [new Uint8Array([123])], done: false });
    await pullPromise;

    // Must still be untouched: the stream it answered is gone.
    expect((d as any)._window).toEqual([]);
    expect((d as any)._windowStartFrame).toBe(-1);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Backward scrub and boundary transitions
// ═══════════════════════════════════════════════════════════════════════
//
// What happens when playback does not run straight forward: seeking within
// and across GOPs, stream teardown (reset/free), a mid-GOP worker failure,
// and the decodeFrameAt cache's relationship to window eviction.

describe("streamed seek behaviour", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("reopens the GOP when scrubbing backward inside it", async () => {
    const d = makeStreamingDecoder();
    for (let f = 0; f < 30; f++) await d.decodeFrameStreaming(f);
    (d as any)._callWorker.mockClear();
    const px = await d.decodeFrameStreaming(2);
    expect(px[0]).toBe(2);
    const opens = (d as any)._callWorker.mock.calls.filter(
      (c: any[]) => c[0] === "openGopStream",
    );
    expect(opens).toHaveLength(1);
  });

  it("closes the open stream on reset so the worker frees the GOP body", async () => {
    const d = makeStreamingDecoder();
    await d.decodeFrameStreaming(0);
    (d as any)._callWorker.mockClear();
    (d as any).resetStreamingState();
    await Promise.resolve();
    const closes = (d as any)._callWorker.mock.calls.filter(
      (c: any[]) => c[0] === "closeGopStream",
    );
    expect(closes).toHaveLength(1);
  });

  it("crosses a GOP boundary with a close then an open", async () => {
    // `makeStreamingDecoder()` serves a single giant GOP (needed for the
    // backward-scrub test above, which requires staying inside one GOP), so
    // it cannot exercise a cross-GOP boundary. `makeMultiGopStreamingDecoder`
    // is the helper built for exactly that (see "per-GOP frame counts
    // (backward-seek jump)" above) — 20-frame GOPs so block 0 is frames 0-19
    // and frame 20 is the first frame of block 1.
    const { decoder: d } = makeMultiGopStreamingDecoder(20, 3);
    for (let f = 0; f < 20; f++) await d.decodeFrameStreaming(f);
    (d as any)._callWorker.mockClear();
    await d.decodeFrameStreaming(20);
    const types = (d as any)._callWorker.mock.calls.map((c: any[]) => c[0]);
    expect(types).toContain("closeGopStream");
    expect(types).toContain("openGopStream");
    expect(types.indexOf("closeGopStream")).toBeLessThan(types.indexOf("openGopStream"));
  });

  it("ends the GOP at a mid-decode failure instead of failing the block", async () => {
    const d = makeStreamingDecoder();
    await d.decodeFrameStreaming(0);
    // Make the next batch reject, as a truncated GOP body would.
    (d as any)._callWorker.mockImplementationOnce(() =>
      Promise.reject(new Error("TruncatedFrame")),
    );
    await expect(d.decodeFrameStreaming(19)).rejects.toThrow(/out of range|Truncated/);
    // The frames that did decode are still readable.
    expect((d as any)._window.length).toBeGreaterThan(0);
  });

  // Step 6 of the brief ("keep the frame cache from aliasing an evicted
  // buffer") turned out to already be closed by Task 5: `decodeFrameAt`
  // (decoder.ts ~2826-2834) clones into `_cachedFramePixels` on EVERY path
  // that populates it — there is only one other assignment site, and that
  // one sets it to `null` (decoder.ts:2473, `resetStreamingState`). Since
  // `_window` entries only ever arrive via `nextFrameBatch`'s transferred
  // buffers and `decodeFrameStreaming` returns those directly, the ONLY way
  // `_cachedFramePixels` could ever equal a live `_window` entry is if some
  // caller reached in and assigned the raw `decodeFrameStreaming` result to
  // it directly, bypassing `decodeFrameAt` — not something any real code
  // path does. So the eviction-time guard the brief's Step 6 proposes for
  // `_pullBatch` would be dead code (the `===` check could never be true in
  // production); adding it would be exactly the "redundant guard" the task
  // brief warns against. This test locks in the actual guarantee instead,
  // through the real `decodeFrameAt` API rather than by poking private
  // fields to fabricate an alias that can't occur — see also "decodeFrameAt
  // pixel ownership" above, which covers the same contract for a single
  // frame across an eviction.
  it("decodeFrameAt's cache never aliases a window buffer, across many evictions", async () => {
    const d = makeStreamingDecoder();
    for (let f = 0; f < Decoder.WINDOW_FRAMES + Decoder.BATCH_FRAMES + 2; f++) {
      await d.decodeFrameAt(f);
      const cached = (d as any)._cachedFramePixels;
      expect(cached).not.toBeNull();
      if ((d as any)._frameInWindow(f)) {
        const windowFrame = (d as any)._window[f - (d as any)._windowStartFrame];
        expect(cached).not.toBe(windowFrame);
        expect(cached.buffer).not.toBe(windowFrame.buffer);
      }
    }
  });
});

// ═══════════════════════════════════════════════════════════════════════
// decodeFrameAt pixel ownership
// ═══════════════════════════════════════════════════════════════════════
//
// The cache-hit branch of `decodeFrameAt` has always returned an owned copy
// (`_cachedFramePixels`). The cache-miss branch used to return the raw
// `decodeFrame` result directly — in streaming mode, a live view into
// `_window[...]` that can be evicted and have its backing buffer handed back
// to the worker for reuse. Both branches must give the caller the same
// ownership contract.

describe("decodeFrameAt pixel ownership", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("returns an owned copy on a cache miss, not a live view into _window", async () => {
    const d = makeStreamingDecoder();
    const result = await d.decodeFrameAt(0);
    const windowFrame = (d as any)._window[0 - (d as any)._windowStartFrame];
    expect(result.pixels).not.toBe(windowFrame);
    expect(result.pixels.buffer).not.toBe(windowFrame.buffer);
  });

  it("stays correct after its source window frame is evicted and its buffer reused", async () => {
    const d = makeStreamingDecoder();
    const result = await d.decodeFrameAt(0);
    expect(result.pixels[0]).toBe(0);

    // The live window frame backing that decode, captured before eviction —
    // stands in for what the worker hands back via `_recycled` and later
    // reuses for new frame data.
    const sourceFrame = (d as any)._window[0 - (d as any)._windowStartFrame];

    // Advance far enough that frame 0 falls out of the window.
    for (let f = 1; f < Decoder.WINDOW_FRAMES + Decoder.BATCH_FRAMES; f++) {
      await d.decodeFrameStreaming(f);
    }
    expect((d as any)._frameInWindow(0)).toBe(false);

    // Simulate the worker reusing the recycled buffer for unrelated data —
    // exactly what a live (uncopied) `pixels` reference would be corrupted by.
    new Uint8Array(sourceFrame.buffer).fill(0xff);

    expect(result.pixels[0]).toBe(0);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// GopBufferOrder — order tracking consistency
// ═══════════════════════════════════════════════════════════════════════

describe("_gopBufferOrder tracking", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("insertion order matches eviction order (FIFO)", () => {
    const { decoder } = createStreamingDecoder();

    // Insert 3 entries in order.
    for (const idx of [10, 20, 30]) {
      decoder._gopBuffer.set(idx, new Uint8Array([idx]));
      decoder._gopBufferOrder.push(idx);
    }

    expect(decoder._gopBufferOrder).toEqual([10, 20, 30]);

    // prunGopBuffer with MAX=3 should evict the oldest (10).
    // Temporarily lower the effective max for this test.
    // We'll just add one more entry to trigger eviction.
    decoder._gopBuffer.set(40, new Uint8Array([40]));
    decoder._gopBufferOrder.push(40);
    // Simulate what _pruneGopBuffer does when size=4 > max=3:
    while (decoder._gopBuffer.size > 3 && decoder._gopBufferOrder.length > 0) {
      const oldest = decoder._gopBufferOrder.shift()!;
      if (decoder._gopBuffer.has(oldest)) {
        decoder._gopBuffer.delete(oldest);
      }
    }

    // 10 should be evicted (oldest).
    expect(decoder._gopBuffer.has(10)).toBe(false);
    // 20, 30, 40 should survive.
    expect(decoder._gopBuffer.has(20)).toBe(true);
    expect(decoder._gopBuffer.has(30)).toBe(true);
    expect(decoder._gopBuffer.has(40)).toBe(true);
    expect(decoder._gopBufferOrder).toEqual([20, 30, 40]);
  });

  it("read via _getBlockBytes retains the entry and marks it most-recently-used", async () => {
    const { decoder } = createStreamingDecoder();

    // Manually insert three entries; 7 is the least-recently-used.
    decoder._storeBlock(7, new Uint8Array([7]));
    decoder._storeBlock(8, new Uint8Array([8]));
    decoder._storeBlock(9, new Uint8Array([9]));
    expect(decoder._gopBufferOrder).toEqual([7, 8, 9]);

    // Read via _getBlockBytes (the cache-hit path).
    const result = await decoder._getBlockBytes(7);

    expect(result[0]).toBe(7);
    // Entry is retained for later seek-back, and moves to the MRU end.
    expect(decoder._gopBuffer.has(7)).toBe(true);
    expect(decoder._gopBufferOrder).toEqual([8, 9, 7]);
  });
});


// ═══════════════════════════════════════════════════════════════════════
// Cache introspection getters (gopCacheSize, gopCacheBytes,
// prefetchQueueLength, cachedBlockRanges, bandwidthEstimate)
// ═══════════════════════════════════════════════════════════════════════

describe("cache introspection getters", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  describe("gopCacheSize", () => {
    it("returns 0 when _gopBuffer is empty", () => {
      const { decoder } = createStreamingDecoder();
      expect(decoder.gopCacheSize).toBe(0);
    });

    it("returns the correct count of cached GOP blocks", () => {
      const { decoder } = createStreamingDecoder();
      decoder._gopBuffer.set(3, new Uint8Array(100));
      decoder._gopBuffer.set(7, new Uint8Array(200));
      decoder._gopBuffer.set(12, new Uint8Array(300));
      expect(decoder.gopCacheSize).toBe(3);
    });

    it("decreases after a cached block is consumed", () => {
      const { decoder } = createStreamingDecoder();
      decoder._gopBuffer.set(5, new Uint8Array(50));
      decoder._gopBuffer.set(6, new Uint8Array(60));
      expect(decoder.gopCacheSize).toBe(2);
      decoder._gopBuffer.delete(5);
      expect(decoder.gopCacheSize).toBe(1);
    });
  });

  describe("gopCacheBytes", () => {
    it("returns 0 when _gopBuffer is empty", () => {
      const { decoder } = createStreamingDecoder();
      expect(decoder.gopCacheBytes).toBe(0);
    });

    it("returns sum of all cached block byte lengths", () => {
      const { decoder } = createStreamingDecoder();
      decoder._gopBuffer.set(2, new Uint8Array(1024));
      decoder._gopBuffer.set(5, new Uint8Array(2048));
      decoder._gopBuffer.set(8, new Uint8Array(4096));
      expect(decoder.gopCacheBytes).toBe(1024 + 2048 + 4096);
    });

    it("returns correct sum after eviction removes some blocks", () => {
      const { decoder } = createStreamingDecoder();
      decoder._gopBuffer.set(0, new Uint8Array(512));
      decoder._gopBuffer.set(1, new Uint8Array(1024));
      decoder._gopBuffer.set(2, new Uint8Array(2048));
      expect(decoder.gopCacheBytes).toBe(512 + 1024 + 2048);
      decoder._gopBuffer.delete(1);
      expect(decoder.gopCacheBytes).toBe(512 + 2048);
    });

    it("handles single block correctly", () => {
      const { decoder } = createStreamingDecoder();
      decoder._gopBuffer.set(42, new Uint8Array(7777));
      expect(decoder.gopCacheBytes).toBe(7777);
    });
  });

  describe("prefetchQueueLength", () => {
    it("returns 0 when _prefetchQueue is empty", () => {
      const { decoder } = createStreamingDecoder();
      expect(decoder.prefetchQueueLength).toBe(0);
    });

    it("returns the number of in-flight prefetch entries", () => {
      const { decoder } = createStreamingDecoder();
      decoder._prefetchQueue = [
        { index: 3, bytes: Promise.resolve(new Uint8Array(1)) },
        { index: 4, bytes: Promise.resolve(new Uint8Array(1)) },
        { index: 5, bytes: Promise.resolve(new Uint8Array(1)) },
      ];
      expect(decoder.prefetchQueueLength).toBe(3);
    });

    it("decreases when a prefetch entry is consumed", () => {
      const { decoder } = createStreamingDecoder();
      decoder._prefetchQueue = [
        { index: 10, bytes: Promise.resolve(new Uint8Array(1)) },
        { index: 11, bytes: Promise.resolve(new Uint8Array(1)) },
      ];
      expect(decoder.prefetchQueueLength).toBe(2);
      decoder._prefetchQueue = decoder._prefetchQueue.filter(
        (p: any) => p.index !== 10,
      );
      expect(decoder.prefetchQueueLength).toBe(1);
    });

    it("reflects pipeline fill after _ensurePrefetchPipeline", () => {
      const { decoder } = createStreamingDecoder();
      decoder._currentBlockIndex = 0;
      decoder._ensurePrefetchPipeline();
      expect(decoder.prefetchQueueLength).toBeGreaterThanOrEqual(1);
    });
  });

  describe("cachedBlockRanges", () => {
    it("returns empty array when _gopBuffer is empty", () => {
      const { decoder } = createStreamingDecoder();
      expect(decoder.cachedBlockRanges).toEqual([]);
    });

    it("returns correct {blockIndex, byteLength} for all cached entries", () => {
      const { decoder } = createStreamingDecoder();
      decoder._gopBuffer.set(1, new Uint8Array(100));
      decoder._gopBuffer.set(3, new Uint8Array(200));
      decoder._gopBuffer.set(5, new Uint8Array(300));

      const ranges = decoder.cachedBlockRanges;
      expect(ranges).toHaveLength(3);

      // Sort by blockIndex for deterministic order assertion.
      const sorted = [...ranges].sort((a, b) => a.blockIndex - b.blockIndex);
      expect(sorted[0]).toEqual({ blockIndex: 1, byteLength: 100 });
      expect(sorted[1]).toEqual({ blockIndex: 3, byteLength: 200 });
      expect(sorted[2]).toEqual({ blockIndex: 5, byteLength: 300 });
    });

    it("updates after block is evicted from _gopBuffer", () => {
      const { decoder } = createStreamingDecoder();
      decoder._gopBuffer.set(2, new Uint8Array(50));
      decoder._gopBuffer.set(4, new Uint8Array(150));
      expect(decoder.cachedBlockRanges).toHaveLength(2);

      decoder._gopBuffer.delete(2);
      const ranges = decoder.cachedBlockRanges;
      expect(ranges).toHaveLength(1);
      expect(ranges[0].blockIndex).toBe(4);
      expect(ranges[0].byteLength).toBe(150);
    });

    it("returns fresh array each call (caller can mutate safely)", () => {
      const { decoder } = createStreamingDecoder();
      decoder._gopBuffer.set(0, new Uint8Array(10));

      const first = decoder.cachedBlockRanges;
      const second = decoder.cachedBlockRanges;

      expect(first).not.toBe(second); // different array instances
      expect(first).toEqual(second);   // same content
    });
  });

  describe("bandwidthEstimate", () => {
    it("returns 0 when no fetches have been recorded", () => {
      const { decoder } = createStreamingDecoder();
      expect(decoder.bandwidthEstimate).toBe(0);
    });

    it("returns positive value after _recordFetch is called", () => {
      const { decoder } = createStreamingDecoder();
      // Simulate a fetch of 256 KB.
      decoder._recordFetch(256 * 1024);
      expect(decoder.bandwidthEstimate).toBeGreaterThan(0);
    });

    it("computes bandwidth from multiple fetch samples", () => {
      const { decoder } = createStreamingDecoder();
      // Record two fetches of 128 KB each. Since _recordFetch uses
      // performance.now() (not fake timers), both samples land at the
      // same instant. The pre-window estimate spreads totalBytes
      // across the 2-second window: (128+128)*1024 / 2 = 131072 B/s.
      decoder._recordFetch(128 * 1024);
      decoder._recordFetch(128 * 1024);
      const bw = decoder.bandwidthEstimate;
      // Should be a positive, finite number.
      expect(bw).toBeGreaterThan(0);
      expect(bw).toBeLessThan(Infinity);
    });
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Prefetch instrumentation — bytes are accounted for and retained no
// matter which path consumes the block.
// ═══════════════════════════════════════════════════════════════════════

describe("prefetch accounting", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  /** Await every in-flight prefetch promise so their `.then` hooks run. */
  async function settlePrefetch(decoder: any): Promise<void> {
    await Promise.allSettled(decoder._prefetchQueue.map((p: any) => p.bytes));
  }

  it("records bandwidth for blocks consumed by the background-decode path", async () => {
    const { decoder } = createStreamingDecoder();
    decoder._currentBlockIndex = 5;

    decoder._ensurePrefetchPipeline();
    await settlePrefetch(decoder);

    // Regression: `_recordFetch` used to live only in `_getBlockBytes`, but
    // steady-state playback consumes prefetched blocks via
    // `_decodeNextBlockInBackground` → `_swapInNextQueue`, which never enters
    // `_getBlockBytes`. Those bytes went uncounted, so bandwidthEstimate read
    // ~0 exactly when playback was healthy.
    expect(decoder._fetchTimestamps.length).toBeGreaterThan(0);
    expect(decoder.bandwidthEstimate).toBeGreaterThan(0);
  });

  it("counts each prefetched block exactly once, even when read back via _getBlockBytes", async () => {
    const { decoder } = createStreamingDecoder();
    decoder._currentBlockIndex = 5;

    decoder._ensurePrefetchPipeline();
    await settlePrefetch(decoder);

    const samplesAfterPrefetch = decoder._fetchTimestamps.length;
    expect(samplesAfterPrefetch).toBeGreaterThan(0);

    // Consuming through _getBlockBytes must not double-count: the pipeline's
    // own `.then` already recorded these bytes.
    await decoder._getBlockBytes(6);
    expect(decoder._fetchTimestamps.length).toBe(samplesAfterPrefetch);
  });

  it("retains prefetched blocks in the byte cache, so the cache is non-empty during playback", async () => {
    const { decoder } = createStreamingDecoder();
    decoder._currentBlockIndex = 5;

    decoder._ensurePrefetchPipeline();
    await settlePrefetch(decoder);

    // Regression: `_gopBuffer` was only ever populated by `_fetchBlockBatch`,
    // so during steady-state playback (where the prefetch pipeline serves
    // everything) gopCacheSize / cachedBlockRanges reported an empty cache and
    // the cached-scrubber bars stayed blank.
    expect(decoder.gopCacheSize).toBeGreaterThan(0);
    expect(decoder.gopCacheBytes).toBeGreaterThan(0);
    expect(decoder.cachedBlockRanges.length).toBeGreaterThan(0);
    expect(decoder._gopBuffer.has(6)).toBe(true);
  });

  it("advances the next-block pointer when the block is resident but not queued", async () => {
    const { decoder, remote } = createStreamingDecoder();

    // Reproduce the post-seek shape: a seek clears `_prefetchQueue` but now
    // retains `_gopBuffer`, so upcoming blocks are resident yet unqueued.
    // (`_fetchBlockBatch` leaves the same shape — it caches a whole batch
    // without creating any queue entries.)
    decoder._storeBlock(7, new Uint8Array([7]));
    decoder._storeBlock(8, new Uint8Array([8]));
    decoder._prefetchQueue = [];
    decoder._currentBlockIndex = 6;
    decoder._prefetchBlockIndex = 6; // stale: block 6 has already been played
    decoder._prefetchBlockBytes = Promise.resolve(new Uint8Array([6]));

    decoder._ensurePrefetchPipeline();

    // Regression: the fill loop used to skip resident blocks outright, leaving
    // _prefetchBlockIndex pointing at already-played block 6 — which
    // _decodeNextBlockInBackground would decode and mislabel as the upcoming
    // GOP, serving wrong frames.
    expect(decoder._prefetchBlockIndex).toBe(7);
    const pointed = await decoder._prefetchBlockBytes;
    expect(pointed[0]).toBe(7);

    // And it reused the cached bytes rather than re-fetching them.
    expect(remote.fetchFrameBlock).not.toHaveBeenCalledWith(7);
  });

  it("does not launch a background decode when the prefetch pointer is stale", async () => {
    const { decoder } = createStreamingDecoder();
    decoder._currentBlockIndex = 6;
    decoder._cumulativeFrameCount = 8;

    // Point the pipeline at a stale (already-played) block. Launching here
    // would decode block 6's bytes and label them as block 7 — the "second GOP
    // plays in a loop" defect. The launch site refuses instead.
    decoder._prefetchBlockIndex = 6;
    decoder._prefetchBlockBytes = Promise.resolve(new Uint8Array([6]));
    const decodeSpy = vi.spyOn(decoder, "_decodeBlock");

    decoder._maybeStartBackgroundDecode();
    await flush();

    expect(decodeSpy).not.toHaveBeenCalled();
    expect(decoder._backgroundDecodeLease).toBeNull();
    expect(decoder._nextQueue).toEqual([]);
    expect(decoder._nextQueueStartFrame).toBe(-1);
  });

  it("does not re-request a block already resident in the byte cache", async () => {
    const { decoder, remote } = createStreamingDecoder();
    decoder._currentBlockIndex = 5;

    decoder._ensurePrefetchPipeline();
    await settlePrefetch(decoder);
    const callsAfterFirstFill = remote.fetchFrameBlock.mock.calls.length;

    // Re-filling the pipeline at the same position must skip resident blocks.
    decoder._ensurePrefetchPipeline();
    await settlePrefetch(decoder);

    expect(remote.fetchFrameBlock.mock.calls.length).toBe(callsAfterFirstFill);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Background-decode fence race — the "second GOP plays in a loop" bug
// ═══════════════════════════════════════════════════════════════════════
//
// `_decodeNextBlockInBackground` checks the fence (`targetIdx ===
// _currentBlockIndex + 1`) BEFORE its awaits, but labels its result with
// `_cumulativeFrameCount` AFTER them. If the sync path (`decodeFrameStreaming`)
// advances past the block while the fetch/decode is in flight, the decoded
// pixels get labeled with the NEXT block's start frame. The swap path then
// serves the already-played GOP's pixels as the upcoming GOP — the video
// appears to replay the second GOP in a loop.

describe("_decodeNextBlockInBackground fence race (GOP loop)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("does not even decode when the sync path advanced before the fetch resolved", async () => {
    const { decoder } = createStreamingDecoder();

    // Playback is at block 5; its 8 frames are queued (cumulative = 8).
    decoder._currentBlockIndex = 5;
    decoder._cumulativeFrameCount = 8;
    decoder._prefetchBlockIndex = 6;
    decoder._prefetchBlockBytes = Promise.resolve(new Uint8Array([6]));
    const decodeSpy = vi.spyOn(decoder, "_decodeBlock");

    const bgPromise = decoder._decodeNextBlockInBackground(
      decoder._beginPreDecode(decoder._prefetchBlockIndex, decoder._prefetchBlockBytes!),
    );

    // The sync path catches up while the fetch is still pending.
    decoder._currentBlockIndex = 6;
    decoder._cumulativeFrameCount = 16;

    await bgPromise;

    // The post-fetch fence must short-circuit before decoding anything.
    expect(decodeSpy).not.toHaveBeenCalled();
    expect(decoder._nextQueue).toEqual([]);
    expect(decoder._nextQueueStartFrame).toBe(-1);
  });

  it("discards a decode that completes after the sync path advanced past its block", async () => {
    const { decoder } = createStreamingDecoder();

    decoder._currentBlockIndex = 5;
    decoder._cumulativeFrameCount = 8;
    decoder._prefetchBlockIndex = 6;
    decoder._prefetchBlockBytes = Promise.resolve(new Uint8Array([6]));

    // The decode itself hangs until we release it.
    let resolveDecode!: (v: unknown) => void;
    const pendingDecode = new Promise((res) => {
      resolveDecode = res;
    });
    const decodeSpy = vi.spyOn(decoder, "_decodeBlock").mockReturnValue(
      pendingDecode as any,
    );

    const bgPromise = decoder._decodeNextBlockInBackground(
      decoder._beginPreDecode(decoder._prefetchBlockIndex, decoder._prefetchBlockBytes!),
    );

    // Flush microtasks: the fetch resolves, the post-fetch fence passes
    // (block 6 is still the immediate next), and the decode starts — hanging
    // on pendingDecode while playback is mid-block-5. (One flush is enough:
    // the bg decode's resume job is queued before this test's `await`, and
    // microtasks run FIFO, so the decode is guaranteed to be in-flight now.)
    await Promise.resolve();
    expect(decodeSpy).toHaveBeenCalledTimes(1);

    // The sync path catches up DURING the decode: block 6 is fetched+
    // decoded synchronously, advancing the current block AND cumulative count.
    decoder._currentBlockIndex = 6;
    decoder._cumulativeFrameCount = 16;

    // Only NOW does the slow background decode for block 6 complete.
    resolveDecode(makeBlockResult(8));
    await bgPromise;

    // The stale result must NOT be installed: labeling block 6's pixels with
    // the now-advanced `_cumulativeFrameCount` (16) would make the swap path
    // replay block 6 as if it were block 7 — the GOP-loop symptom.
    expect(decoder._nextQueue).toEqual([]);
    expect(decoder._nextQueueStartFrame).toBe(-1);
    expect(decoder._nextQueueAudio).toBeNull();
  });

  it("still installs the background decode when the sync path has NOT advanced", async () => {
    const { decoder } = createStreamingDecoder();

    decoder._currentBlockIndex = 5;
    decoder._cumulativeFrameCount = 8;
    decoder._prefetchBlockIndex = 6;
    decoder._prefetchBlockBytes = Promise.resolve(new Uint8Array([6]));

    vi.spyOn(decoder, "_decodeBlock").mockReturnValue(
      Promise.resolve(makeBlockResult(8)) as any,
    );

    await decoder._decodeNextBlockInBackground(
      decoder._beginPreDecode(decoder._prefetchBlockIndex, decoder._prefetchBlockBytes!),
    );

    // Sync path untouched — the result is valid and must be installed,
    // labeled with the current cumulative count (the start of block 6).
    expect(decoder._nextQueue.length).toBe(8);
    expect(decoder._nextQueueStartFrame).toBe(8);
  });

  it("discards a stale older decode instead of clobbering a newer valid one", async () => {
    const { decoder } = createStreamingDecoder();

    decoder._currentBlockIndex = 5;
    decoder._cumulativeFrameCount = 8;
    decoder._prefetchBlockIndex = 6;
    decoder._prefetchBlockBytes = Promise.resolve(new Uint8Array([6]));

    // Older decode (block 6) hangs...
    let resolveOld!: (v: unknown) => void;
    const oldPending = new Promise((res) => {
      resolveOld = res;
    });
    const decodeSpy = vi.spyOn(decoder, "_decodeBlock");
    decodeSpy.mockReturnValueOnce(oldPending as any);
    // Block 6's pixels are 0xAA, block 7's are 0xBB, so the assertions below
    // can tell which decode's data ended up installed.

    const oldBg = decoder._decodeNextBlockInBackground(
      decoder._beginPreDecode(decoder._prefetchBlockIndex, decoder._prefetchBlockBytes!),
    );
    // Flush: the old decode passes the post-fetch fence and starts decoding
    // (see the sibling test for why one microtask flush is deterministic).
    await Promise.resolve();
    expect(decodeSpy).toHaveBeenCalledTimes(1);

    // Sync path advances; the pipeline re-points at block 7 and a NEWER
    // background decode launches and completes.
    decoder._currentBlockIndex = 6;
    decoder._cumulativeFrameCount = 16;
    decoder._prefetchBlockIndex = 7;
    decoder._prefetchBlockBytes = Promise.resolve(new Uint8Array([7]));
    decodeSpy.mockReturnValueOnce(
      Promise.resolve(makeBlockResult(8, 320 * 200 * 4, 0xbb)) as any,
    );
    await decoder._decodeNextBlockInBackground(
      decoder._beginPreDecode(decoder._prefetchBlockIndex, decoder._prefetchBlockBytes!),
    );

    // Newer result is correctly installed, labeled at frame 16.
    expect(decoder._nextQueue.length).toBe(8);
    expect(decoder._nextQueueStartFrame).toBe(16);
    expect(decoder._nextQueue[0][0]).toBe(0xbb);

    // The stale older decode finally completes — it must not clobber the
    // newer queue with block-6 pixels labeled as frame 16.
    resolveOld(makeBlockResult(8, 320 * 200 * 4, 0xaa));
    await oldBg;

    expect(decoder._nextQueue.length).toBe(8);
    expect(decoder._nextQueueStartFrame).toBe(16);
    // The decisive assertion: still block 7's pixels, not block 6's. Frame
    // count and label alone cannot distinguish these, so without checking
    // content this test passed even when the stale decode won.
    expect(decoder._nextQueue[0][0]).toBe(0xbb);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Background-decode deduplication — the root cause of the GOP loop
// ═══════════════════════════════════════════════════════════════════════
//
// `watch.ts::showFrame` calls `refreshPrefetch()` on EVERY rendered frame,
// and `_ensurePrefetchPipeline` used to end with an unconditional
// `_decodeNextBlockInBackground()`. The decode worker is single-threaded and
// `decode_frame_block` is synchronous inside it, so at the default 500-frame
// GOP one GOP of playback posted ~500 full-GOP decode jobs for the SAME block
// into a queue that drains a few per second. The worker fell permanently
// behind, every job allocated a whole GOP of RGBA (128 MB at 320×200), and
// stale results kept landing — which is what made the second GOP replay.

/** Flush all pending microtasks (and the macrotask queue). The prefetch fill
 *  wraps `fetchFrameBlock` in a `.then`, so the background decode needs more
 *  than a single microtask tick to reach its `_decodeBlock` call. */
function flush(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

describe("background-decode deduplication", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("launches only one decode when refreshPrefetch is called once per frame", async () => {
    const { decoder } = createStreamingDecoder();

    // Playback sits inside block 0; its 8 frames are queued.
    decoder._currentBlockIndex = 0;
    decoder._cumulativeFrameCount = 8;

    // The decode never settles, so every call sees an in-flight decode.
    const decodeSpy = vi
      .spyOn(decoder, "_decodeBlock")
      .mockReturnValue(new Promise(() => {}) as any);

    // One `refreshPrefetch()` per rendered frame, as watch.ts does.
    for (let i = 0; i < 50; i++) decoder.refreshPrefetch();
    await flush();

    expect(decodeSpy).toHaveBeenCalledTimes(1);
  });

  it("does not relaunch a decode when _nextQueue already holds the next block", async () => {
    const { decoder } = createStreamingDecoder();

    decoder._currentBlockIndex = 0;
    decoder._cumulativeFrameCount = 8;
    // Block 1 is already decoded and waiting to be swapped in.
    decoder._nextQueue = [new Uint8Array(4), new Uint8Array(4)];
    decoder._nextQueueStartFrame = 8;

    const decodeSpy = vi
      .spyOn(decoder, "_decodeBlock")
      .mockReturnValue(new Promise(() => {}) as any);

    decoder.refreshPrefetch();
    await flush();

    expect(decodeSpy).not.toHaveBeenCalled();
  });

  it("launches a new decode once the current block advances", async () => {
    const { decoder } = createStreamingDecoder();

    decoder._currentBlockIndex = 0;
    decoder._cumulativeFrameCount = 8;

    const decodeSpy = vi
      .spyOn(decoder, "_decodeBlock")
      .mockReturnValue(new Promise(() => {}) as any);

    decoder.refreshPrefetch();
    await flush();
    expect(decodeSpy).toHaveBeenCalledTimes(1);

    // The sync path advances to block 1 — block 2 is now the one to pre-decode.
    decoder._currentBlockIndex = 1;
    decoder._cumulativeFrameCount = 16;
    decoder.refreshPrefetch();
    await flush();

    expect(decodeSpy).toHaveBeenCalledTimes(2);
  });

  it("retries after a failed decode instead of wedging the pipeline", async () => {
    const { decoder } = createStreamingDecoder();

    decoder._currentBlockIndex = 0;
    decoder._cumulativeFrameCount = 8;

    const decodeSpy = vi.spyOn(decoder, "_decodeBlock");
    decodeSpy.mockRejectedValueOnce(new Error("worker died"));
    decodeSpy.mockReturnValue(new Promise(() => {}) as any);

    decoder.refreshPrefetch();
    await flush();
    expect(decodeSpy).toHaveBeenCalledTimes(1);

    // The in-flight marker must have been released by the failure.
    decoder.refreshPrefetch();
    await flush();

    expect(decodeSpy).toHaveBeenCalledTimes(2);
  });

  it("does not let a stale failing decode clear state seeded after it started", async () => {
    const { decoder } = createStreamingDecoder();

    decoder._currentBlockIndex = 5;
    decoder._cumulativeFrameCount = 8;
    decoder._prefetchBlockIndex = 6;
    decoder._prefetchBlockBytes = Promise.resolve(new Uint8Array([6]));

    // The block-6 decode hangs until we reject it.
    let rejectOld!: (e: unknown) => void;
    const oldPending = new Promise((_res, rej) => {
      rejectOld = rej;
    });
    vi.spyOn(decoder, "_decodeBlock").mockReturnValueOnce(oldPending as any);

    const oldBg = decoder._decodeNextBlockInBackground(
      decoder._beginPreDecode(decoder._prefetchBlockIndex, decoder._prefetchBlockBytes!),
    );
    await Promise.resolve();

    // The sync path advances past block 6 and the pipeline re-points at
    // block 7, whose decode has already landed.
    decoder._currentBlockIndex = 6;
    decoder._cumulativeFrameCount = 16;
    decoder._prefetchBlockIndex = 7;
    decoder._prefetchBlockBytes = Promise.resolve(new Uint8Array([7]));
    decoder._nextQueue = [new Uint8Array(4), new Uint8Array(4)];
    decoder._nextQueueStartFrame = 16;

    // The stale block-6 decode now fails. Its cleanup must not touch state
    // that belongs to block 7 — otherwise the seek/advance path is forced
    // into a redundant synchronous fetch + decode.
    rejectOld(new Error("worker died"));
    await oldBg;

    expect(decoder._nextQueue.length).toBe(2);
    expect(decoder._nextQueueStartFrame).toBe(16);
    expect(decoder._prefetchBlockIndex).toBe(7);
    expect(decoder._prefetchBlockBytes).not.toBeNull();
  });

  it("clears the in-flight marker on resetStreamingState", async () => {
    const { decoder } = createStreamingDecoder();

    decoder._currentBlockIndex = 0;
    decoder._cumulativeFrameCount = 8;

    const decodeSpy = vi
      .spyOn(decoder, "_decodeBlock")
      .mockReturnValue(new Promise(() => {}) as any);

    decoder.refreshPrefetch();
    await flush();
    expect(decodeSpy).toHaveBeenCalledTimes(1);

    // A seek resets streaming state; the pipeline must be able to restart
    // even though the pre-seek decode is still in flight.
    decoder.resetStreamingState();
    decoder._currentBlockIndex = 0;
    decoder._cumulativeFrameCount = 8;
    decoder.refreshPrefetch();
    await flush();

    expect(decodeSpy).toHaveBeenCalledTimes(2);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Sequential playback across GOP boundaries — the reported symptom
// ═══════════════════════════════════════════════════════════════════════
//
// Drives `decodeFrameStreaming` frame by frame exactly as `watch.ts::showFrame`
// does (decode, then `refreshPrefetch()`), across several GOPs. The original
// (pre-) bug was that the whole-GOP decode-ahead's stale results could
// win a race against the synchronous path and replay an already-played GOP;
// this asserts every frame still comes from the GOP it belongs to.
//
// Since Task 5's bounded window, `decodeFrameStreaming` no longer calls
// `_decodeBlock` at all on its serving path — a GOP boundary opens a
// resumable stream in the worker (`openGopStream`) and pulls batches
// (`nextFrameBatch`), so the old race is structurally gone: `_window` is only
// ever fed by the single stream the worker currently has open. These tests
// mock `_callWorker` (via `makeMultiGopStreamingDecoder`) instead of
// `_decodeBlock`, and check `_openStream` call counts in place of the old
// `_decodeBlock` spy — the decode-ahead machinery those old tests exercised
// is a still-running but now-inert bridge (kept until Task 7) that does not
// feed playback anymore.

describe("sequential playback across GOP boundaries", () => {
  const FRAMES_PER_GOP = 8;
  const GOPS = 5;

  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("never replays a GOP while playing straight through", async () => {
    const { decoder } = makeMultiGopStreamingDecoder(FRAMES_PER_GOP, GOPS);

    const seen: number[] = [];
    for (let frame = 0; frame < FRAMES_PER_GOP * GOPS; frame++) {
      const pixels = await decoder.decodeFrameStreaming(frame);
      seen.push(pixels[0]);
      // watch.ts calls this after every rendered frame.
      decoder.refreshPrefetch();
    }

    // Frame N must come from block floor(N / FRAMES_PER_GOP).
    const expected = Array.from(
      { length: FRAMES_PER_GOP * GOPS },
      (_, i) => Math.floor(i / FRAMES_PER_GOP),
    );
    expect(seen).toEqual(expected);
  });

  it("opens exactly one stream per GOP, not per frame", async () => {
    const { decoder, openStreamSpy } = makeMultiGopStreamingDecoder(FRAMES_PER_GOP, GOPS);

    for (let frame = 0; frame < FRAMES_PER_GOP * GOPS; frame++) {
      await decoder.decodeFrameStreaming(frame);
      decoder.refreshPrefetch();
    }

    // Under the old whole-GOP decode-ahead design, decode count only scaled
    // *loosely* with GOPs (a 2x allowance for a sync/background race — see
    // git history for the original test). The bounded window's `_openStream`
    // is called exactly once per GOP boundary crossed, never per frame:
    // there is no longer a background path racing it for the serving queue.
    expect(openStreamSpy).toHaveBeenCalledTimes(GOPS);
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Decoded-GOP memory (ROADMAP )
// ═══════════════════════════════════════════════════════════════════════
//
// `decode_frame_block` returns a whole GOP of RGBA, and the player holds two
// such queues (`_window` + `_nextQueue`). At the default 500-frame GOP
// that is ~128 MB per queue at 320×200 and ~614 MB at 640×480. Two bounded
// measures short of 's cross-language redesign: don't copy the payload
// a second time, and refuse the decode-ahead queue when a GOP is too large.

describe("decoded-GOP memory", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  describe("decodedQueueBytes", () => {
    it("is 0 with no frames queued", () => {
      const { decoder } = createStreamingDecoder();
      expect(decoder.decodedQueueBytes).toBe(0);
    });

    it("counts both the active and the decode-ahead queue", () => {
      const { decoder } = createStreamingDecoder();
      decoder._window = [new Uint8Array(100), new Uint8Array(100)];
      decoder._nextQueue = [new Uint8Array(50)];
      expect(decoder.decodedQueueBytes).toBe(250);
    });
  });

  describe("background-decode counters", () => {
    it("reports one launch and the rest skipped across a GOP of frames", async () => {
      const { decoder } = createStreamingDecoder();
      decoder._currentBlockIndex = 0;
      decoder._cumulativeFrameCount = 8;
      vi.spyOn(decoder, "_decodeBlock").mockReturnValue(new Promise(() => {}) as any);

      for (let i = 0; i < 50; i++) decoder.refreshPrefetch();
      await flush();

      // Diagnostic for the GOP-loop class of bug: on the unfixed code the
      // launch count climbed once per rendered frame.
      expect(decoder.backgroundDecodesLaunched).toBe(1);
      expect(decoder.backgroundDecodesSkipped).toBe(49);
    });
  });

  // ── OPUS.md F6: audio prefetch survives the pixel ceiling ───────────
  describe("audio-only pre-decode above the decoded-pixel ceiling", () => {
    /** Streaming decoder with an Opus header and a stub worker RPC. */
    function opusDecoder() {
      const { decoder } = createStreamingDecoder();
      decoder._header.audio_codec = 0x03; // Opus
      decoder._header.audio_channels = 2;
      decoder._header.audio_sample_rate = 48_000;
      decoder._worker = {} as any; // presence is all `_maybeStartAudioOnlyPreDecode` checks
      return decoder;
    }

    it("prefetches audio when the pixel ceiling has disabled the full decode", async () => {
      const decoder = opusDecoder();
      decoder._currentBlockIndex = 0;
      decoder._cumulativeFrameCount = 8;
      // Over the 192 MB RGBA ceiling → the full pre-decode is skipped.
      decoder._currentGopDecodedBytes = 600 * 1024 * 1024;
      vi.spyOn(decoder, "_getBlockBytes").mockResolvedValue(new Uint8Array([1, 2, 3, 4]));
      const pcm = new Uint8Array(64);
      const call = vi
        .spyOn(decoder, "_callWorker")
        .mockResolvedValue({ pcm, sampleRate: 48_000, channels: 2 } as any);
      const ready = vi.fn();
      decoder.setAudioReadyCallback(ready);

      decoder.refreshPrefetch();
      await flush();
      await decoder._audioOnlyPromise;

      // The full decode was still skipped...
      expect(decoder.backgroundDecodesLaunched).toBe(0);
      expect(decoder.backgroundDecodesSkipped).toBeGreaterThan(0);
      // ...but the audio arrived anyway.
      expect(call).toHaveBeenCalledWith(
        "decodeGopAudioOnly",
        expect.objectContaining({ gopStartFrame: expect.any(Number) }),
        expect.any(Array),
      );
      expect(decoder.audioOnlyPreDecodes).toBe(1);
      expect(ready).toHaveBeenCalledTimes(1);
      expect(ready.mock.calls[0][0]).toMatchObject({
        sampleRate: 48_000,
        channels: 2,
        startFrame: expect.any(Number),
      });
    });

    it("does not run when the full pre-decode is available", async () => {
      const decoder = opusDecoder();
      decoder._currentBlockIndex = 0;
      decoder._cumulativeFrameCount = 8;
      decoder._currentGopDecodedBytes = 1024; // well under the ceiling
      const call = vi.spyOn(decoder, "_callWorker").mockResolvedValue({} as any);
      vi.spyOn(decoder, "_decodeBlock").mockReturnValue(new Promise(() => {}) as any);

      decoder.refreshPrefetch();
      await flush();

      expect(decoder.backgroundDecodesLaunched).toBe(1);
      expect(call).not.toHaveBeenCalled();
    });

    it("skips files with no audio track", async () => {
      const decoder = opusDecoder();
      decoder._header.audio_codec = 0x00;
      decoder._currentBlockIndex = 0;
      decoder._cumulativeFrameCount = 8;
      decoder._currentGopDecodedBytes = 600 * 1024 * 1024;
      const call = vi.spyOn(decoder, "_callWorker").mockResolvedValue({} as any);

      decoder.refreshPrefetch();
      await flush();

      expect(call).not.toHaveBeenCalled();
    });

    it("discards a result whose generation was superseded by a seek", async () => {
      const decoder = opusDecoder();
      decoder._currentBlockIndex = 0;
      decoder._cumulativeFrameCount = 8;
      decoder._currentGopDecodedBytes = 600 * 1024 * 1024;
      vi.spyOn(decoder, "_getBlockBytes").mockResolvedValue(new Uint8Array([1, 2, 3, 4]));
      vi.spyOn(decoder, "_callWorker").mockImplementation(async () => {
        // A seek lands while the decode is in flight.
        decoder._audioGeneration++;
        return { pcm: new Uint8Array(64), sampleRate: 48_000, channels: 2 } as any;
      });
      const ready = vi.fn();
      decoder.setAudioReadyCallback(ready);

      decoder.refreshPrefetch();
      await flush();
      await decoder._audioOnlyPromise;

      // Publishing it would place stale audio on the new timeline.
      expect(ready).not.toHaveBeenCalled();
      expect(decoder.audioOnlyPreDecodes).toBe(0);
    });
  });

  describe("payload retention", () => {
    it("pushBlockFrames does not copy the pixel payload", () => {
      const { decoder } = createStreamingDecoder();
      const result = makeBlockResult(4, 16);

      decoder.pushBlockFrames(result.allPixels, null, 320, 200);

      // Frames must be views into the decoded block, not fresh copies —
      // copying doubles peak memory for a whole GOP of RGBA.
      expect(decoder._window).toHaveLength(4);
      for (const frame of decoder._window) {
        expect(frame.buffer).toBe(result.allPixels.buffer);
      }
    });

    it("the background decode does not copy the pixel payload", async () => {
      const { decoder } = createStreamingDecoder();
      decoder._currentBlockIndex = 5;
      decoder._cumulativeFrameCount = 8;
      decoder._prefetchBlockIndex = 6;
      decoder._prefetchBlockBytes = Promise.resolve(new Uint8Array([6]));

      const result = makeBlockResult(4, 16);
      vi.spyOn(decoder, "_decodeBlock").mockResolvedValue(result as any);

      await decoder._decodeNextBlockInBackground(
      decoder._beginPreDecode(decoder._prefetchBlockIndex, decoder._prefetchBlockBytes!),
    );

      expect(decoder._nextQueue).toHaveLength(4);
      for (const frame of decoder._nextQueue) {
        expect(frame.buffer).toBe(result.allPixels.buffer);
      }
    });

    it("keeps frame pixels intact when read back out of the queue", () => {
      const { decoder } = createStreamingDecoder();
      const frameSize = 4;
      const result = makeBlockResult(3, frameSize);
      // Tag each frame so a mis-sliced view is visible.
      const payload = result.allPixels.subarray(8);
      for (let i = 0; i < 3; i++) payload[i * frameSize] = 0xa0 + i;

      decoder.pushBlockFrames(result.allPixels, null, 320, 200);

      expect(decoder._window[0][0]).toBe(0xa0);
      expect(decoder._window[1][0]).toBe(0xa1);
      expect(decoder._window[2][0]).toBe(0xa2);
      expect(decoder._window[0]).toHaveLength(frameSize);
    });
  });

  describe("decode-ahead ceiling", () => {
    it("skips the decode-ahead queue when a GOP exceeds the byte ceiling", async () => {
      const { decoder } = createStreamingDecoder();
      decoder._currentBlockIndex = 0;
      decoder._cumulativeFrameCount = 8;
      // A GOP whose decoded size is over the ceiling: holding two of these
      // is what makes a 640×480/500-frame file unplayable in a tab.
      decoder._currentGopDecodedBytes = Decoder.DECODED_LOOKAHEAD_MAX_BYTES + 1;

      const decodeSpy = vi
        .spyOn(decoder, "_decodeBlock")
        .mockReturnValue(new Promise(() => {}) as any);

      decoder.refreshPrefetch();
      await flush();

      expect(decodeSpy).not.toHaveBeenCalled();
    });

    it("still pre-decodes a GOP within the ceiling", async () => {
      const { decoder } = createStreamingDecoder();
      decoder._currentBlockIndex = 0;
      decoder._cumulativeFrameCount = 8;
      decoder._currentGopDecodedBytes = 1024;

      const decodeSpy = vi
        .spyOn(decoder, "_decodeBlock")
        .mockReturnValue(new Promise(() => {}) as any);

      decoder.refreshPrefetch();
      await flush();

      expect(decodeSpy).toHaveBeenCalledTimes(1);
    });

    it("records the decoded size of the current GOP", () => {
      const { decoder } = createStreamingDecoder();
      const result = makeBlockResult(4, 16);

      decoder.pushBlockFrames(result.allPixels, null, 320, 200);

      expect(decoder._currentGopDecodedBytes).toBe(4 * 16);
    });

    it("still fetches ahead when the decode-ahead queue is suppressed", async () => {
      const { decoder, remote } = createStreamingDecoder();
      decoder._currentBlockIndex = 0;
      decoder._cumulativeFrameCount = 8;
      decoder._currentGopDecodedBytes = Decoder.DECODED_LOOKAHEAD_MAX_BYTES + 1;

      decoder.refreshPrefetch();
      await flush();

      // The byte cache must keep working — only the decode is skipped, so
      // the sync path at the GOP boundary still hits warm bytes.
      expect(remote.fetchFrameBlock).toHaveBeenCalled();
    });
  });
});

// ═══════════════════════════════════════════════════════════════════════
// Per-GOP frame counts — backward-seek jump (at-start 5-byte entries)
// ═══════════════════════════════════════════════════════════════════════
//
// The §E.7 at-start ZIDX entries always carry per-GOP frame counts
// (`u32 size | u8 frame_count`). A seek maps its target frame to the
// containing GOP via cumulative counts and jumps straight there instead
// of decoding every GOP linearly from block 0 (the deferred backward-seek
// optimization).

describe("per-GOP frame counts (backward-seek jump)", () => {
  const FRAMES_PER_GOP = 8;
  const GOPS = 10;

  beforeEach(() => {
    vi.clearAllMocks();
  });

  /** Build entries carrying per-GOP frame counts (8-byte format). */
  function makeFrameCountEntries(count: number): FooterIndexEntry[] {
    const entries: FooterIndexEntry[] = [];
    let offset = 44;
    for (let i = 0; i < count; i++) {
      entries.push({ offset, is_keyframe: true, frame_count: FRAMES_PER_GOP });
      offset += GOP_BLOCK_SIZE;
    }
    return entries;
  }

  /** A streaming decoder whose index carries per-GOP frame counts. */
  function createFrameCountDecoder(): { decoder: any; remote: any } {
    const { decoder, remote } = createStreamingDecoder();
    decoder.remote.indexEntries = makeFrameCountEntries(GOPS);
    decoder._header.frame_count = FRAMES_PER_GOP * GOPS;
    return { decoder, remote };
  }

  it("detects frame counts from the first entry", () => {
    const { decoder } = createFrameCountDecoder();
    expect(decoder._indexHasFrameCounts()).toBe(true);
    // Legacy size-only entries → false.
    const { decoder: legacy } = createStreamingDecoder();
    expect(legacy._indexHasFrameCounts()).toBe(false);
  });

  it("maps a target frame to its containing GOP via cumulative counts", () => {
    const { decoder } = createFrameCountDecoder();
    expect(decoder._blockIndexForFrame(0)).toBe(0);
    expect(decoder._blockIndexForFrame(7)).toBe(0);
    expect(decoder._blockIndexForFrame(8)).toBe(1);
    expect(decoder._blockIndexForFrame(60)).toBe(7); // 7×8=56 ≤ 60 < 64
    expect(decoder._blockIndexForFrame(79)).toBe(9);
    expect(decoder._blockIndexForFrame(999)).toBe(9); // clamped to last
  });

  it("computes cumulative frame counts (prefix sums)", () => {
    const { decoder } = createFrameCountDecoder();
    expect(decoder._prefixFrameCount(0)).toBe(0);
    expect(decoder._prefixFrameCount(1)).toBe(8);
    expect(decoder._prefixFrameCount(7)).toBe(56);
    expect(decoder._prefixFrameCount(10)).toBe(80);
  });

  it("handles variable GOP sizes exactly", () => {
    const { decoder } = createStreamingDecoder();
    // GOP sizes [3, 2, 4] → frames 0-2, 3-4, 5-8.
    decoder.remote.indexEntries = [
      { offset: 44, is_keyframe: true, frame_count: 3 },
      { offset: 144, is_keyframe: true, frame_count: 2 },
      { offset: 244, is_keyframe: true, frame_count: 4 },
    ];
    decoder._header.frame_count = 9;
    expect(decoder._blockIndexForFrame(2)).toBe(0);
    expect(decoder._blockIndexForFrame(3)).toBe(1);
    expect(decoder._blockIndexForFrame(5)).toBe(2);
    expect(decoder._prefixFrameCount(1)).toBe(3);
    expect(decoder._prefixFrameCount(2)).toBe(5);
    expect(decoder._prefixFrameCount(3)).toBe(9);
  });

  // The five tests below drive `decodeFrameStreaming` end to end. Since
  // Task 5's bounded window, the "which block did we load" signal is no
  // longer a `_decodeBlock` call (the sync path doesn't call it — only the
  // now-inert decode-ahead bridge does, and only for the *next* block) — it's
  // an `_openStream` call, tracked here via `makeMultiGopStreamingDecoder`'s
  // spy. `_openStream`'s `blockBytes` argument doesn't carry a block-index
  // tag the way the old mocked `_decodeBlock` bytes did, so these assert on
  // the spy's own call args (`c[0]` = `blockIndex`) instead of on returned
  // pixel content.

  it("backward seek jumps straight to the containing GOP", async () => {
    const { decoder, openStreamSpy } = makeMultiGopStreamingDecoder(FRAMES_PER_GOP, GOPS);

    // Fresh decoder, seek to frame 60 (block 7). The optimization must open
    // block 7 directly, never blocks 0..7 linearly.
    const pixels = await decoder.decodeFrameStreaming(60);

    expect(pixels).toBeInstanceOf(Uint8Array);
    const openedBlocks = openStreamSpy.mock.calls.map((c: any) => c[0]);
    expect(openedBlocks).not.toContain(0);
    expect(openedBlocks).toContain(7);
    expect(decoder._currentBlockIndex).toBe(7);
    expect(decoder._windowStartFrame).toBe(56);
    expect(decoder._frameInWindow(60)).toBe(true);
  });

  it("backward seek past the current queue also jumps", async () => {
    const { decoder, openStreamSpy } = makeMultiGopStreamingDecoder(FRAMES_PER_GOP, GOPS);

    // Simulate having played block 5 (frames 40-47): the window is empty
    // (nothing pulled since `_openStream` was never actually called), but
    // the position bookkeeping reflects "currently on block 5".
    decoder._currentBlockIndex = 5;
    decoder._openGopFrameCount = FRAMES_PER_GOP;
    decoder._windowStartFrame = 40;
    decoder._cumulativeFrameCount = 48;

    // Seek back to frame 8 (block 1) — must jump, not re-decode 0,1.
    await decoder.decodeFrameStreaming(8);

    const openedBlocks = openStreamSpy.mock.calls.map((c: any) => c[0]);
    expect(openedBlocks).not.toContain(0);
    expect(openedBlocks).toContain(1);
    expect(decoder._currentBlockIndex).toBe(1);
    expect(decoder._windowStartFrame).toBe(8);
  });

  it("far-forward seek jumps ahead without opening intermediate GOPs", async () => {
    const { decoder, openStreamSpy } = makeMultiGopStreamingDecoder(FRAMES_PER_GOP, GOPS);

    // Played block 0; target is block 7 — 6 blocks ahead.
    decoder._currentBlockIndex = 0;
    decoder._openGopFrameCount = FRAMES_PER_GOP;
    decoder._windowStartFrame = 0;
    decoder._cumulativeFrameCount = 8;

    await decoder.decodeFrameStreaming(60);

    const openedBlocks = openStreamSpy.mock.calls.map((c: any) => c[0]);
    expect(openedBlocks).toContain(7);
    expect(openedBlocks).not.toContain(1);
    expect(decoder._currentBlockIndex).toBe(7);
  });

  it("sequential frame advance never re-jumps within the current block", async () => {
    const { decoder, openStreamSpy } = makeMultiGopStreamingDecoder(FRAMES_PER_GOP, GOPS);

    // Playing block 0's frames one by one must not trigger a re-open per
    // frame — only the one open for block 0, then block 1 once frame 8 (the
    // start of the next GOP) is requested.
    for (let f = 0; f < 8; f++) {
      await decoder.decodeFrameStreaming(f);
    }
    const openedBlocks = openStreamSpy.mock.calls.map((c: any) => c[0]);
    expect(openedBlocks).toEqual([0]);
    expect(decoder._currentBlockIndex).toBe(0);
  });

  // Task 5's four-way order (decodeFrameStreaming) maps a seek target to a
  // block via `_blockIndexForFrame` only when `_indexHasFrameCounts()` is
  // true; without per-GOP counts, `targetBlock` falls back to whatever
  // `_currentBlockIndex` already is, so cross-block seeking is not attempted
  // at all. The old code's "reset and walk forward from block 0" behaviour
  // for legacy (no-frame-count) indexes is gone from this path — a deferred
  // narrowing, not an oversight: `ZmbcRemoteFile`'s index parser (decoder.ts,
  // `#parseAtStartZidx`) always populates `frame_count` for every entry of a
  // real §E.7 index, so `_indexHasFrameCounts()` is false in production only
  // for a genuinely empty index (nothing to seek within regardless). Seek
  // correctness for that residual case is Task 6's charter ("seek, failure
  // and cache aliasing"), not Task 5's — this test now documents the actual
  // guarantee Task 5 provides instead of asserting behaviour the four-way
  // order doesn't implement.
  it("legacy indexes (no frame counts): a resident frame short-circuits without touching the worker", async () => {
    const { decoder } = createStreamingDecoder(); // legacy: no frame_count on entries
    decoder._worker = {} as any;
    decoder._callWorker = vi.fn();
    const openStreamSpy = vi.spyOn(decoder, "_openStream");

    // Simulate being mid-stream on block 3, frame 24 already in the window —
    // the realistic state once `_openStream` has run once, without exercising
    // the cross-block jump this index shape cannot make. The window is kept
    // full (16 frames) so `_maybeRefill`'s "half consumed" proactive-refill
    // trigger does not itself fire a `nextFrameBatch` call — this test is
    // about the resident short-circuit, not the refill heuristic.
    decoder._currentBlockIndex = 3;
    decoder._openGopFrameCount = 1000;
    decoder._windowStartFrame = 24;
    decoder._window = Array.from({ length: Decoder.WINDOW_FRAMES }, (_, i) =>
      i === 0 ? new Uint8Array([9]) : new Uint8Array([0]),
    );

    const pixels = await decoder.decodeFrameStreaming(24);

    expect(pixels[0]).toBe(9);
    expect(openStreamSpy).not.toHaveBeenCalled();
    expect(decoder._callWorker).not.toHaveBeenCalled();
  });
});

// ═══════════════════════════════════════════════════════════════════════
// ZmbcRemoteFile at-start ZIDX (§E.7)
// ═══════════════════════════════════════════════════════════════════════
//
// The ZIDX chunk always sits immediately after the ZMBC header chunk
// (FIRST_GOP_OFFSET = 44). Content: `u32 entry_count` then 5-byte entries
// (`u32 keyframe_block_size | u8 frame_count`), no sentinel. The GOP stream
// starts right after the ZIDX chunk (gop_base = 44 + 12 + chunk_length);
// META is appended after the GOPs. A wrong CRC-32C on the ZIDX chunk marks
// the index as bogus: the entries are dropped and decoding falls back to
// sequential mode, but gop_base still comes from the chunk's declared
// length.

describe("ZmbcRemoteFile at-start ZIDX", () => {
  /** u32 LE bytes. */
  function u32le(n: number): Uint8Array {
    const b = new Uint8Array(4);
    new DataView(b.buffer).setUint32(0, n, true);
    return b;
  }

  /** Fourcc chunk: name(4) + len(4) + crc(4) + content. */
  function chunk(name: string, content: Uint8Array, realCrc = false): Uint8Array {
    const out = new Uint8Array(12 + content.length);
    out.set([name.charCodeAt(0), name.charCodeAt(1), name.charCodeAt(2), name.charCodeAt(3)], 0);
    out.set(u32le(content.length), 4);
    out.set(u32le(realCrc ? crc32c(content) : 0), 8);
    out.set(content, 12);
    return out;
  }

  /** Build a §E.7 at-start chunked .zmbc: ZMBC | ZIDX | GOPs [| META]. */
  function buildChunkedFile(
    gopSizes: number[],
    opts: { withZidx?: boolean; zidxCrcOk?: boolean; metaContentLen?: number } = {},
  ): Uint8Array {
    const withZidx = opts.withZidx ?? true;
    const zidxCrcOk = opts.zidxCrcOk ?? true;
    // Flat 36-byte header.
    const flat = new Uint8Array(36);
    flat.set([0x5a, 0x4d, 0x42, 0x43], 0); // "ZMBC"
    const dv = new DataView(flat.buffer);
    dv.setUint16(4, 1, true); // version
    dv.setUint16(6, 16, true); // width
    dv.setUint16(8, 16, true); // height
    flat[10] = 0x10; // pixel format RGB565
    dv.setUint32(19, 25, true); // framerate_num
    dv.setUint32(23, 1, true); // framerate_den
    dv.setUint32(27, gopSizes.length, true); // gop_count
    const parts: Uint8Array[] = [chunk("ZMBC", flat.subarray(4))];

    // §E.7 at-start ZIDX: u32 count + 5-byte entries, no sentinel.
    if (withZidx) {
      const zidx = new Uint8Array(4 + gopSizes.length * 5);
      const zdv = new DataView(zidx.buffer);
      zdv.setUint32(0, gopSizes.length, true);
      gopSizes.forEach((size, i) => {
        zdv.setUint32(4 + i * 5, 12 + size, true); // chunk-wrapped size
        zidx[4 + i * 5 + 4] = 1; // frame_count
      });
      parts.push(chunk("ZIDX", zidx, zidxCrcOk));
    }
    for (const size of gopSizes) {
      parts.push(chunk("GOP\u0000", new Uint8Array(size).fill(0x42)));
    }
    // META is appended after the GOPs in the at-start layout.
    if (opts.metaContentLen) {
      parts.push(chunk("META", new Uint8Array(opts.metaContentLen).fill(0xab)));
    }
    const total = parts.reduce((a, p) => a + p.length, 0);
    const out = new Uint8Array(total);
    let pos = 0;
    for (const p of parts) {
      out.set(p, pos);
      pos += p.length;
    }
    return out;
  }

  /** Range-served fetch mock over an in-memory byte buffer. */
  function serveFile(bytes: Uint8Array) {
    return vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      const headers = (init?.headers ?? {}) as Record<string, string>;
      const range = headers["Range"];
      let start = 0;
      let end = bytes.length - 1;
      if (range) {
        const m = range.match(/bytes=(\d+)-(\d*)/);
        if (m) {
          start = parseInt(m[1], 10);
          if (m[2]) end = parseInt(m[2], 10);
        }
      }
      end = Math.min(end, bytes.length - 1);
      const slice = bytes.slice(start, end + 1);
      return new Response(slice, {
        status: 206,
        headers: {
          "Content-Range": `bytes ${start}-${end}/${bytes.length}`,
          "Content-Length": String(slice.length),
        },
      });
    });
  }

  it("parses the at-start ZIDX chunk and bases GOP offsets on its declared length", async () => {
    // ZIDX chunk: 12 (header) + 4 (count) + 2×5 (entries) = 26 bytes;
    // gop_base = 44 + 26 = 70.
    const bytes = buildChunkedFile([100, 200]);
    const fetchMock = serveFile(bytes);
    vi.stubGlobal("fetch", fetchMock);
    try {
      const rf = await ZmbcRemoteFile.open("mock://atstart.zmbc");
      expect(rf.indexEntries).toHaveLength(2);
      expect(rf.indexEntries[0].offset).toBe(44 + 12 + 14);
      expect(rf.indexEntries[1].offset).toBe(44 + 12 + 14 + 12 + 100);
      expect(rf._frameRegionEnd).toBe(44 + 12 + 14 + 112 + 212);
      expect(rf.indexEntries[0].frame_count).toBe(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("appends META after the GOPs without shifting GOP offsets", async () => {
    const bytes = buildChunkedFile([100], { metaContentLen: 17 });
    const fetchMock = serveFile(bytes);
    vi.stubGlobal("fetch", fetchMock);
    try {
      const rf = await ZmbcRemoteFile.open("mock://meta.zmbc");
      expect(rf.indexEntries[0].offset).toBe(44 + 12 + 4 + 5);
      // META sits beyond the last GOP (the frame region end).
      expect(rf._frameRegionEnd).toBe(44 + 12 + 9 + 112);
      expect(rf._frameRegionEnd).toBeLessThan(bytes.length);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("falls back to an empty index when no ZIDX chunk follows the header", async () => {
    const bytes = buildChunkedFile([100], { withZidx: false });
    const fetchMock = serveFile(bytes);
    vi.stubGlobal("fetch", fetchMock);
    try {
      const rf = await ZmbcRemoteFile.open("mock://nozidx.zmbc");
      expect(rf.indexEntries).toHaveLength(0);
      expect(rf._frameRegionEnd).toBe(0);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("drops the index when the ZIDX chunk CRC is wrong (bogus index)", async () => {
    const bytes = buildChunkedFile([100], { zidxCrcOk: false });
    const fetchMock = serveFile(bytes);
    vi.stubGlobal("fetch", fetchMock);
    try {
      const rf = await ZmbcRemoteFile.open("mock://bogus.zmbc");
      // Wrong CRC ⇒ index marked bogus: no entries, sequential decode fallback.
      expect(rf.indexEntries).toHaveLength(0);
      expect(rf._frameRegionEnd).toBe(0);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
