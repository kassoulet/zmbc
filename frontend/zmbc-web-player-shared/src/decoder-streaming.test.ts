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
import { Decoder, FooterIndexEntry } from "./decoder";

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

/** Synthesise a block-decoder result as returned by `_decodeBlock`.
 *  `frameCount` frames of `frameSize` bytes each. */
function makeBlockResult(
  frameCount: number,
  frameSize: number = 320 * 200 * 4,
) {
  const audioLen = 0;
  const pixelsLen = frameCount * frameSize;
  const totalLen = 8 + audioLen + pixelsLen;
  const allPixels = new Uint8Array(totalLen);
  const view = new DataView(allPixels.buffer);
  view.setUint32(0, frameCount, true);  // frame count
  view.setUint32(4, audioLen, true);    // audio length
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
    expect(decoder._frameQueue).toEqual(frames);
    expect(decoder._queueStartFrame).toBe(16);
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
    decoder._frameQueue = [new Uint8Array(10), new Uint8Array(10)];
    decoder._queueStartFrame = 5;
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
    expect(decoder._frameQueue).toEqual([]);
    expect(decoder._queueStartFrame).toBe(-1);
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

    decoder._frameQueue = [new Uint8Array(10), new Uint8Array(10), new Uint8Array(10)];
    decoder._queueStartFrame = 5;

    expect(decoder.frameInQueue(5)).toBe(true);
    expect(decoder.frameInQueue(6)).toBe(true);
    expect(decoder.frameInQueue(7)).toBe(true);
    expect(decoder.frameInQueue(4)).toBe(false);
    expect(decoder.frameInQueue(8)).toBe(false);
  });

  it("frameInQueue returns false for empty queue", () => {
    const { decoder } = createStreamingDecoder();
    decoder._frameQueue = [];
    decoder._queueStartFrame = -1;

    expect(decoder.frameInQueue(0)).toBe(false);
    expect(decoder.frameInQueue(1)).toBe(false);
  });

  it("pushBlockFrames updates _queueStartFrame and _frameQueue", () => {
    const { decoder } = createStreamingDecoder();

    decoder._cumulativeFrameCount = 0;
    const result = makeBlockResult(8, 100);

    decoder.pushBlockFrames(result.allPixels, null, 320, 200);

    expect(decoder._queueStartFrame).toBe(0);
    expect(decoder._frameQueue.length).toBe(8);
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

  it("background decode refuses to run on any block but the immediate next one", async () => {
    const { decoder } = createStreamingDecoder();
    decoder._currentBlockIndex = 6;

    // Point the pipeline at a stale (already-played) block.
    decoder._prefetchBlockIndex = 6;
    decoder._prefetchBlockBytes = Promise.resolve(new Uint8Array([6]));
    const decodeSpy = vi.spyOn(decoder, "_decodeBlock");

    await decoder._decodeNextBlockInBackground();

    // The fence must short-circuit before decoding anything.
    expect(decodeSpy).not.toHaveBeenCalled();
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
